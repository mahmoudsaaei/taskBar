//! Matching, ranking and grouping of results. Pure logic, no Windows calls.

use std::cmp::Ordering;
use std::time::SystemTime;

use muelle_config::{SearchConfig, SearchKeyword};

use crate::calc;
use crate::contents;
use crate::dictionary::Definition;
use crate::history::History;
use crate::strings::Strings;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    App,
    Setting,
    Folder,
    File,
    Calculator,
    Url,
    Web,
    /// A one-line definition, which opens the full one.
    Definition,
    /// The full definition of a word.
    FullDefinition,
    /// A message that cannot be opened.
    Notice,
}

/// Something that can be searched for and opened.
#[derive(Clone, Debug)]
pub struct Entry {
    pub kind: Kind,
    pub name: String,
    /// Path, URI or `shell:` name to open. For the calculator and full
    /// definitions, the text to copy.
    pub target: String,
    /// Last modification time captured during background indexing so the UI
    /// thread never calls `std::fs::metadata` while typing.
    pub modified: Option<SystemTime>,
    /// Replaces the usual second line.
    note: Option<Box<str>>,
    /// Lowercased name.
    lower: String,
    /// Lowercased name with word boundaries (including camel case) as spaces.
    words: String,
    /// `words` with spaces stripped, for separator-insensitive prefix checks.
    compact: String,
    /// First character of each word in `words`, for initialism matching ("vsc").
    initials: String,
    /// Precomputed path-depth penalty for files and folders.
    depth_penalty: i32,
    /// Cached check for `"uninstall"` in `lower`.
    is_uninstall: bool,
}

impl Entry {
    pub fn new(kind: Kind, name: impl Into<String>, target: impl Into<String>) -> Self {
        let name = name.into();
        let target = target.into();
        let lower = name.to_lowercase();
        let words = split_words(&name);
        let compact: String = words.chars().filter(|&c| c != ' ').collect();
        let initials: String = words.split(' ').filter_map(|w| w.chars().next()).collect();
        let depth_penalty = if matches!(kind, Kind::File | Kind::Folder) {
            target.bytes().filter(|&b| b == b'\\').count().min(20) as i32 * 4
        } else {
            0
        };
        let is_uninstall = lower.contains("uninstall");
        Self {
            kind,
            name,
            target,
            modified: None,
            lower,
            words,
            compact,
            initials,
            depth_penalty,
            is_uninstall,
            note: None,
        }
    }

    pub fn with_modified(mut self, modified: Option<SystemTime>) -> Self {
        self.modified = modified;
        self
    }

    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.note = Some(note.into().into_boxed_str());
        self
    }

    /// The secondary line shown under the name.
    pub fn detail(&self, strings: &Strings) -> String {
        if let Some(note) = &self.note {
            return note.to_string();
        }
        match self.kind {
            Kind::App => strings.application.into(),
            Kind::Setting => strings.system_settings.into(),
            Kind::Folder | Kind::File => match self.target.rfind('\\') {
                Some(i) => self.target[..i].to_string(),
                None => self.target.clone(),
            },
            Kind::Calculator => strings.press_enter_to_copy.into(),
            Kind::Url => strings.open_in_browser.into(),
            Kind::Web => strings.search_the_web.into(),
            Kind::Definition | Kind::FullDefinition | Kind::Notice => String::new(),
        }
    }
}

fn split_words(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    let mut previous: Option<char> = None;
    for c in name.chars() {
        if !c.is_alphanumeric() {
            if !out.is_empty() && !out.ends_with(' ') {
                out.push(' ');
            }
        } else {
            let camel = c.is_uppercase() && previous.is_some_and(char::is_lowercase);
            if camel && !out.ends_with(' ') {
                out.push(' ');
            }
            out.extend(c.to_lowercase());
        }
        previous = Some(c);
    }
    out
}

/// Query metadata computed once per search rather than once per indexed file.
struct PreparedQuery<'a> {
    query: &'a str,
    alnum: String,
    alnum_sep_only: bool,
    tokens: Vec<&'a str>,
    char_len: usize,
    starts_with_unins: bool,
    chosen_target: Option<&'a str>,
    has_uses: bool,
}

impl<'a> PreparedQuery<'a> {
    fn new(query: &'a str, history: &'a History) -> Self {
        let mut alnum = String::with_capacity(query.len());
        let mut alnum_sep_only = true;
        let mut char_len = 0usize;
        for c in query.chars() {
            char_len += 1;
            if c.is_alphanumeric() {
                alnum.push(c);
            } else if c != ' ' && c != '-' {
                alnum_sep_only = false;
            }
        }
        let tokens: Vec<&'a str> = if query.contains(char::is_whitespace) {
            query.split_whitespace().collect()
        } else {
            Vec::new()
        };
        Self {
            query,
            alnum,
            alnum_sep_only,
            tokens,
            char_len,
            starts_with_unins: query.starts_with("unins"),
            chosen_target: history.chosen_for(query),
            has_uses: history.has_uses(),
        }
    }
}

/// How well `q` (already lowercased and trimmed) matches the entry's name.
fn match_score(q: &PreparedQuery<'_>, entry: &Entry) -> Option<i32> {
    let query = q.query;
    let name = entry.lower.as_str();
    if name == query {
        return Some(1000);
    }
    if entry.kind == Kind::File && name.rsplit_once('.').is_some_and(|(stem, _)| stem == query) {
        return Some(950);
    }
    if name.starts_with(query) {
        return Some(800);
    }
    // Ignoring separators: "wifi" finds "Wi-Fi", "7zip" finds "7-Zip".
    if q.alnum_sep_only && entry.compact.starts_with(q.alnum.as_str()) {
        return Some(if entry.compact.len() == q.alnum.len() {
            900
        } else {
            700
        });
    }
    if starts_a_word(&entry.words, query) {
        return Some(650);
    }
    // Initials: "vsc" finds "Visual Studio Code".
    if query.len() >= 2 && entry.initials.starts_with(query) {
        return Some(600);
    }
    if q.tokens.len() >= 2 && q.tokens.iter().all(|t| name.contains(t)) {
        return Some(500);
    }
    if name.contains(query) {
        return Some(400);
    }
    // Loose subsequence matching is only useful on the short app list; on
    // thousands of file names it mostly produces noise.
    if matches!(entry.kind, Kind::App | Kind::Setting) && q.char_len >= 3 {
        return subsequence_score(query, &entry.words);
    }
    None
}

fn starts_a_word(words: &str, query: &str) -> bool {
    words.starts_with(query)
        || words
            .match_indices(' ')
            .any(|(i, _)| words[i + 1..].starts_with(query))
}

fn subsequence_score(query: &str, words: &str) -> Option<i32> {
    let mut wanted = query.chars().filter(|c| !c.is_whitespace()).peekable();
    let first = *wanted.peek()?;
    // The match has to begin at the start of a word.
    let start = words
        .split(' ')
        .scan(0, |offset, word| {
            let at = *offset;
            *offset += word.len() + 1;
            Some((at, word))
        })
        .find(|(_, word)| word.starts_with(first))?
        .0;
    let mut gaps = 0;
    let mut matched_any = false;
    for c in words[start..].chars() {
        match wanted.peek() {
            Some(&w) if w == c => {
                wanted.next();
                matched_any = true;
            }
            Some(_) if matched_any && c != ' ' => gaps += 1,
            _ => {}
        }
    }
    (wanted.peek().is_none() && gaps <= query.len() * 2).then(|| 250 - (gaps as i32 * 8).min(150))
}

/// The rank of an entry whose name matched with `score`.
fn rank(q: &PreparedQuery<'_>, entry: &Entry, history: &History, mut score: i32) -> i32 {
    score += match entry.kind {
        Kind::App => 200,
        Kind::Setting => 80,
        Kind::Folder => 30,
        _ => 0,
    };
    // Prefer short names and files near the top of the tree.
    score -= entry.lower.len().min(60) as i32;
    score -= entry.depth_penalty;
    if entry.is_uninstall && !q.starts_with_unins {
        score -= 400;
    }
    if q.has_uses {
        score += history.frequency_boost(&entry.target);
    }
    if q.chosen_target == Some(entry.target.as_str()) {
        score += 500;
    }
    score
}

/// What a search looks through: `apps` (apps and settings, a short list)
/// whole every time, and `files`, the file index, through `narrowing`.
pub struct Entries<'a, 'n> {
    pub apps: &'a [Entry],
    pub files: &'a [Entry],
    pub narrowing: &'n mut Narrowing,
}

/// The most earlier queries `Narrowing` keeps.
const NARROWING_STEPS: usize = 16;

/// Remembers which files matched the last queries typed, so that typing on
/// looks only at those instead of the whole index, and deleting back finds an
/// earlier query's matches still there.
///
/// This holds because a name that matches a query also matches every query
/// it extends: each test `match_score` applies to a file looks for the query,
/// its words or its letters as a run, never for scattered letters, which
/// only apps and settings are matched by.
#[derive(Default)]
pub struct Narrowing {
    /// How many files the lists below index into.
    files: usize,
    /// Lowercased queries, each extending the one before, with the indices
    /// of the files that matched it.
    steps: Vec<(String, Vec<u32>)>,
}

impl Narrowing {
    /// Forgets every query, for a new index or to free the memory.
    pub fn clear(&mut self) {
        self.steps = Vec::new();
    }

    /// Calls `matches` with each file that can match `query`, which says
    /// whether it did, and remembers those that did.
    fn scan<'a>(
        &mut self,
        query: &str,
        files: &'a [Entry],
        mut matches: impl FnMut(&'a Entry) -> bool,
    ) {
        if self.files != files.len() {
            self.clear();
            self.files = files.len();
        }
        while self
            .steps
            .last()
            .is_some_and(|(earlier, _)| !query.starts_with(earlier.as_str()))
        {
            self.steps.pop();
        }
        let mut test = |&index: &u32| matches(&files[index as usize]);
        let found: Vec<u32> = match self.steps.last() {
            Some((earlier, list)) if earlier == query => {
                list.iter().for_each(|index| {
                    test(index);
                });
                return;
            }
            Some((_, list)) => list.iter().copied().filter(|index| test(index)).collect(),
            None => (0..files.len() as u32)
                .filter(|index| test(index))
                .collect(),
        };
        if self.steps.len() == NARROWING_STEPS {
            self.steps.remove(0);
        }
        self.steps.push((query.to_owned(), found));
    }
}

/// Calls `found` with every entry whose name matches, and how well.
fn scan<'a>(
    q: &PreparedQuery<'_>,
    entries: Entries<'a, '_>,
    mut found: impl FnMut(&'a Entry, i32),
) {
    for entry in entries.apps {
        if let Some(score) = match_score(q, entry) {
            found(entry, score);
        }
    }
    entries.narrowing.scan(q.query, entries.files, |entry| {
        let score = match_score(q, entry);
        if let Some(score) = score {
            found(entry, score);
        }
        // Loosely matched kinds are kept in case a longer query matches them.
        score.is_some() || matches!(entry.kind, Kind::App | Kind::Setting)
    });
}

#[inline]
fn cmp_ranked(a: &(i32, &Entry), b: &(i32, &Entry)) -> Ordering {
    b.0.cmp(&a.0)
        .then_with(|| a.1.lower.cmp(&b.1.lower))
        .then_with(|| a.1.target.cmp(&b.1.target))
}

/// Keeps only the best `limit` ranked entries in exact sorted order, avoiding
/// large match allocations and O(N log N) full sorts on short queries.
struct TopK<'a> {
    limit: usize,
    items: Vec<(i32, &'a Entry)>,
}

impl<'a> TopK<'a> {
    fn new(limit: usize) -> Self {
        Self {
            limit,
            items: Vec::with_capacity(limit),
        }
    }

    #[inline]
    fn push(&mut self, score: i32, entry: &'a Entry) {
        if self.limit == 0 {
            return;
        }
        let candidate = (score, entry);
        if self.items.len() == self.limit {
            let last = &self.items[self.limit - 1];
            if score < last.0 || (score == last.0 && cmp_ranked(&candidate, last) != Ordering::Less)
            {
                return;
            }
            self.items.pop();
        }
        let pos = self
            .items
            .partition_point(|existing| cmp_ranked(existing, &candidate) == Ordering::Less);
        self.items.insert(pos, candidate);
    }
}

/// The most rows that can ever be shown.
pub const MAX_ROWS: usize = 12;

/// The kinds listed under headings of their own, and how many of each first.
const SECTIONS: [(Kind, usize); 4] = [
    (Kind::App, 4),
    (Kind::Setting, 2),
    (Kind::Folder, 3),
    (Kind::File, 5),
];

/// What the typed text asks for.
#[derive(Debug, PartialEq, Eq)]
pub enum Query<'a> {
    Empty,
    /// `define word`
    Define(&'a str),
    /// `in:words`, searching only inside files.
    Contents(&'a str),
    General(&'a str),
}

impl<'a> Query<'a> {
    pub fn parse(input: &'a str) -> Self {
        let text = input.trim();
        let after = |prefix: &str| {
            text.get(..prefix.len())
                .filter(|start| start.eq_ignore_ascii_case(prefix))
                .map(|_| text[prefix.len()..].trim())
        };
        if text.is_empty() {
            Query::Empty
        } else if let Some(rest) = after("in:") {
            Query::Contents(rest)
        } else if let Some(word) = after("define ") {
            Query::Define(word)
        } else {
            Query::General(text)
        }
    }

    /// The word to look up in the dictionary, if this query could be one.
    pub fn word(&self) -> Option<&'a str> {
        match *self {
            Query::Define(word) => Some(word),
            Query::General(text) => {
                let plausible = (3..=40).contains(&text.chars().count())
                    && text.split_whitespace().count() <= 3
                    && text
                        .chars()
                        .all(|c| c.is_ascii_alphabetic() || matches!(c, ' ' | '-' | '\''));
                plausible.then_some(text)
            }
            _ => None,
        }
    }

    /// The terms to look for inside files and how many files are wanted.
    /// `inline` says whether ordinary searches include file contents.
    pub fn content_search(&self, inline: bool) -> Option<(Vec<String>, usize)> {
        let (text, minimum) = match *self {
            Query::Contents(text) => (text, 2),
            // Short words match nearly everything, and sums and web addresses
            // are not meant as file searches.
            Query::General(text)
                if inline && calc::evaluate(text).is_none() && as_url(text).is_none() =>
            {
                (text, 3)
            }
            _ => return None,
        };
        let terms = contents::terms(text);
        let length: usize = terms.iter().map(|t| t.chars().count()).sum();
        // Extra results make up for any already listed by name.
        (length >= minimum).then_some((terms, MAX_ROWS))
    }
}

/// Progress of the search inside files.
#[derive(Default)]
pub enum Contents {
    #[default]
    Pending,
    Found(Vec<Entry>),
    Unavailable,
}

/// Results gathered separately from the name index.
pub struct Extras<'a> {
    pub definition: Option<&'a Definition>,
    pub has_dictionary: bool,
    pub contents: &'a Contents,
    pub max_rows: usize,
    pub strings: &'static Strings,
}

/// One line in the result list.
#[derive(Clone, Debug)]
pub struct Row {
    pub section: &'static str,
    pub entry: Entry,
    /// What can be typed to reach this result, shown at its right end.
    pub badge: Option<String>,
}

fn row(section: &'static str, entry: Entry) -> Row {
    Row {
        section,
        entry,
        badge: None,
    }
}

/// The categories the results can be narrowed to, in the order of their chips
/// and of Ctrl+1 onwards. Kinds turned off in the settings are left out.
pub fn categories(config: &SearchConfig, strings: &Strings) -> Vec<(Kind, &'static str)> {
    [
        (Kind::App, strings.applications, config.show_apps),
        (
            Kind::File,
            strings.documents,
            config.show_files || config.show_contents,
        ),
        (Kind::Folder, strings.folders, config.show_folders),
        // This program's own settings can always be found.
        (Kind::Setting, strings.system_settings, true),
    ]
    .into_iter()
    .filter(|&(.., shown)| shown)
    .map(|(kind, label, _)| (kind, label))
    .collect()
}

/// The longest learned query shown as a badge.
const MAX_BADGE: usize = 6;

/// The quick key of an entry for `query`: what the user chose it with before,
/// or else its initials when those are being typed.
fn badge(query: &str, entry: &Entry, history: &History) -> Option<String> {
    let length = query.chars().count();
    if entry.target.is_empty() || query.contains(char::is_whitespace) {
        return None;
    }
    if length <= MAX_BADGE && history.chose(query, &entry.target) {
        return Some(query.to_string());
    }
    let named = matches!(entry.kind, Kind::App | Kind::Setting);
    (named && length >= 2 && entry.initials.starts_with(query))
        .then(|| entry.initials.chars().take(MAX_BADGE).collect())
}

fn notice(section: &'static str, title: impl Into<String>, note: &str) -> Row {
    row(section, Entry::new(Kind::Notice, title, "").with_note(note))
}

fn web_row(text: &str, template: &str, strings: &Strings) -> Row {
    let url = template.replace("{query}", &percent_encode(text));
    let title = strings.search_for.replace("{text}", text);
    row(strings.web, Entry::new(Kind::Web, title, url))
}

/// `yt cats` searches the site that `yt` stands for.
fn keyword_row(text: &str, keywords: &[SearchKeyword], strings: &Strings) -> Option<Row> {
    let (word, rest) = text.split_once(char::is_whitespace)?;
    let rest = rest.trim();
    let keyword = keywords
        .iter()
        .find(|k| k.word.eq_ignore_ascii_case(word) && !rest.is_empty())?;
    let url = keyword.url.replace("{query}", &percent_encode(rest));
    // The site first: the typed words may themselves contain "{site}".
    let title = strings
        .search_site_for
        .replace("{site}", keyword.site())
        .replace("{text}", rest);
    let mut found = row(strings.quick_search, Entry::new(Kind::Web, title, url));
    found.badge = Some(keyword.word.clone());
    Some(found)
}

/// `only` narrows an ordinary search to one of the `categories`.
pub fn search(
    input: &str,
    entries: Entries<'_, '_>,
    history: &History,
    config: &SearchConfig,
    extras: &Extras,
    only: Option<Kind>,
) -> Vec<Row> {
    match Query::parse(input) {
        Query::Empty => Vec::new(),
        Query::Define(word) => definition_results(word, config, extras),
        Query::Contents(text) => content_results(text, extras),
        Query::General(text) => {
            let mut rows = match only {
                Some(kind) => category_results(text, kind, entries, history, config, extras),
                None => general_results(text, entries, history, config, extras),
            };
            let query = text.to_lowercase();
            for row in &mut rows {
                if row.badge.is_none() {
                    row.badge = badge(&query, &row.entry, history);
                }
            }
            rows
        }
    }
}

#[inline]
fn entry_allowed(entry: &Entry, config: &SearchConfig) -> bool {
    match entry.kind {
        Kind::App => config.show_apps,
        // This program's own settings can always be found.
        Kind::Setting => config.show_system_settings || !entry.target.starts_with("ms-settings:"),
        Kind::Folder => config.show_folders,
        Kind::File => config.show_files,
        _ => true,
    }
}

fn category_results(
    text: &str,
    kind: Kind,
    entries: Entries<'_, '_>,
    history: &History,
    config: &SearchConfig,
    extras: &Extras,
) -> Vec<Row> {
    let strings = extras.strings;
    let section = categories(config, strings)
        .into_iter()
        .find(|&(k, _)| k == kind)
        .map_or(strings.top_hit, |(_, label)| label);
    let query = text.to_lowercase();
    let prepared = PreparedQuery::new(&query, history);
    let mut top = TopK::new(extras.max_rows);
    scan(&prepared, entries, |entry, score| {
        if entry.kind == kind && entry_allowed(entry, config) {
            top.push(rank(&prepared, entry, history, score), entry);
        }
    });
    let mut rows: Vec<Row> = top
        .items
        .into_iter()
        .map(|(_, e)| row(section, e.clone()))
        .collect();
    // Documents also covers what is found inside them.
    if kind == Kind::File
        && config.show_contents
        && let Contents::Found(files) = extras.contents
    {
        let inside: Vec<Row> = files
            .iter()
            .filter(|file| {
                rows.iter()
                    .all(|r| !r.entry.target.eq_ignore_ascii_case(&file.target))
            })
            .take(extras.max_rows.saturating_sub(rows.len()))
            .map(|file| row(strings.inside_files, file.clone()))
            .collect();
        rows.extend(inside);
    }
    if rows.is_empty() {
        let title = strings.no_results.replace("{text}", text);
        rows.push(notice(section, title, ""));
    }
    rows
}

fn definition_results(word: &str, config: &SearchConfig, extras: &Extras) -> Vec<Row> {
    let strings = extras.strings;
    let first = match extras.definition {
        Some(definition) => row(
            strings.definition_copy,
            Entry::new(Kind::FullDefinition, word, definition.to_text()),
        ),
        None if !extras.has_dictionary => notice(
            strings.definition,
            strings.dictionary_missing,
            strings.dictionary_missing_note,
        ),
        None => notice(
            strings.definition,
            strings.no_definition.replace("{text}", word),
            strings.check_spelling,
        ),
    };
    let mut rows = vec![first];
    if config.show_web_search {
        let query = format!("define {word}");
        rows.push(web_row(&query, config.search_template(), strings));
    }
    rows
}

fn content_results(text: &str, extras: &Extras) -> Vec<Row> {
    let strings = extras.strings;
    let section = strings.inside_files;
    if contents::terms(text).is_empty() {
        return vec![notice(section, strings.type_words, strings.type_words_note)];
    }
    match extras.contents {
        Contents::Found(files) if !files.is_empty() => files
            .iter()
            .take(extras.max_rows)
            .map(|file| row(section, file.clone()))
            .collect(),
        Contents::Found(_) => vec![notice(
            section,
            strings.no_files_contain.replace("{text}", text),
            strings.only_indexed,
        )],
        Contents::Pending => vec![notice(section, strings.searching_inside, "")],
        Contents::Unavailable => vec![notice(
            section,
            strings.search_unavailable,
            strings.search_unavailable_note,
        )],
    }
}

fn general_results<'a>(
    text: &str,
    entries: Entries<'a, '_>,
    history: &History,
    config: &SearchConfig,
    extras: &Extras,
) -> Vec<Row> {
    let query = text.to_lowercase();
    let strings = extras.strings;
    let mut rows = Vec::new();

    if config.keywords_enabled {
        rows.extend(keyword_row(text, &config.keywords, strings));
    }
    if config.show_calculator
        && let Some(value) = calc::evaluate(text)
    {
        let answer = calc::format(value);
        rows.push(row(
            strings.calculator,
            Entry::new(Kind::Calculator, format!("= {answer}"), answer),
        ));
    }
    if config.show_addresses
        && let Some(url) = as_url(text)
    {
        rows.push(row(strings.website, Entry::new(Kind::Url, text, url)));
    }

    let prepared = PreparedQuery::new(&query, history);
    // Keep at most `limit + 1` best matches per section so removing the single
    // overall top hit still leaves up to `limit` items for each section.
    let mut buckets: [TopK<'a>; SECTIONS.len()] = SECTIONS.map(|(_, limit)| TopK::new(limit + 1));
    let mut other_top = TopK::new(1);
    scan(&prepared, entries, |entry, score| {
        if !entry_allowed(entry, config) {
            return;
        }
        let score = rank(&prepared, entry, history, score);
        if let Some(index) = SECTIONS.iter().position(|&(kind, _)| kind == entry.kind) {
            buckets[index].push(score, entry);
        } else {
            other_top.push(score, entry);
        }
    });

    let definition = extras
        .definition
        .filter(|_| config.show_definitions)
        .map(|found| {
            let target = format!("define {}", found.word);
            let entry = Entry::new(Kind::Definition, found.word.as_str(), target);
            row(strings.definition, entry.with_note(found.summary(strings)))
        });
    let files: &[Entry] = match extras.contents {
        Contents::Found(files) if config.show_contents => files,
        _ => &[],
    };

    // Slots are set aside for the web search, definition and content matches,
    // keeping at least one for the best name match.
    let fixed =
        rows.len() + usize::from(config.show_web_search) + usize::from(definition.is_some());
    let free = extras.max_rows.saturating_sub(fixed);
    let content_slots = files
        .len()
        .min(config.content_results as usize)
        .min(free.saturating_sub(1));
    let mut budget = free - content_slots;

    if budget > 0 {
        let mut best: Option<(Option<usize>, (i32, &Entry))> =
            other_top.items.first().copied().map(|item| (None, item));
        for (index, bucket) in buckets.iter().enumerate() {
            if let Some(&candidate) = bucket.items.first()
                && best
                    .as_ref()
                    .is_none_or(|(_, current)| cmp_ranked(&candidate, current) == Ordering::Less)
            {
                best = Some((Some(index), candidate));
            }
        }
        if let Some((source, (_, top_entry))) = best {
            rows.push(row(strings.top_hit, top_entry.clone()));
            if let Some(index) = source {
                buckets[index].items.remove(0);
            }
            budget -= 1;
        }
    }

    let groups: [Vec<&Entry>; SECTIONS.len()] = std::array::from_fn(|i| {
        buckets[i]
            .items
            .iter()
            .take(SECTIONS[i].1)
            .map(|&(_, e)| e)
            .collect()
    });

    // Hand out the remaining slots one per section at a time.
    let mut take = [0usize; SECTIONS.len()];
    while budget > 0 {
        let before = budget;
        for (i, group) in groups.iter().enumerate() {
            if budget > 0 && take[i] < group.len() {
                take[i] += 1;
                budget -= 1;
            }
        }
        if budget == before {
            break;
        }
    }
    for (i, group) in groups.iter().enumerate() {
        let section = match SECTIONS[i].0 {
            Kind::App => strings.applications,
            Kind::Setting => strings.system_settings,
            Kind::Folder => strings.folders,
            _ => strings.documents,
        };
        rows.extend(
            group[..take[i]]
                .iter()
                .map(|&entry| row(section, entry.clone())),
        );
    }

    let inside: Vec<Row> = files
        .iter()
        .filter(|file| {
            rows.iter()
                .all(|r| !r.entry.target.eq_ignore_ascii_case(&file.target))
        })
        .take(content_slots)
        .map(|file| row(strings.inside_files, file.clone()))
        .collect();
    rows.extend(inside);
    rows.extend(definition);
    if config.show_web_search {
        rows.push(web_row(text, config.search_template(), strings));
    }
    rows
}

/// Recognises input such as `github.com/rust-lang` or `https://example.com`.
fn as_url(text: &str) -> Option<String> {
    if text.contains(char::is_whitespace) {
        return None;
    }
    let lower = text.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return (lower.split("//").nth(1)?.len() > 1).then(|| text.to_string());
    }
    let host = lower.split(['/', '?', '#']).next()?;
    let (name, suffix) = host.rsplit_once('.')?;
    // A short list of suffixes, so file names like `notes.txt` stay searches.
    const SUFFIXES: [&str; 16] = [
        "com", "org", "net", "io", "dev", "app", "edu", "gov", "co", "ai", "uk", "de", "ca", "us",
        "tv", "gg",
    ];
    let valid_host = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.');
    (valid_host && SUFFIXES.contains(&suffix)).then(|| format!("https://{text}"))
}

fn percent_encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> SearchConfig {
        SearchConfig {
            engine: muelle_config::SearchEngine::Custom,
            custom_search: "https://example.com/?q={query}".into(),
            max_rows: 10,
            ..SearchConfig::default()
        }
    }
    /// Rows available in these tests.
    const ROWS: usize = 10;

    /// Search with nothing from the dictionary or inside files.
    fn search<'a>(
        input: &str,
        entries: impl IntoIterator<Item = &'a Entry>,
        history: &History,
        config: &SearchConfig,
    ) -> Vec<Row> {
        with_extras(input, entries, history, config, None, &Contents::Pending)
    }

    fn with_extras<'a>(
        input: &str,
        entries: impl IntoIterator<Item = &'a Entry>,
        history: &History,
        config: &SearchConfig,
        definition: Option<&Definition>,
        contents: &Contents,
    ) -> Vec<Row> {
        let extras = Extras {
            definition,
            has_dictionary: true,
            contents,
            max_rows: ROWS,
            strings: &crate::strings::ENGLISH,
        };
        let (apps, files) = split(entries);
        let entries = Entries {
            apps: &apps,
            files: &files,
            narrowing: &mut Narrowing::default(),
        };
        super::search(input, entries, history, config, &extras, None)
    }

    /// Files and folders go to the index, the rest to the short list, as the
    /// app keeps them.
    fn split<'a>(entries: impl IntoIterator<Item = &'a Entry>) -> (Vec<Entry>, Vec<Entry>) {
        entries
            .into_iter()
            .cloned()
            .partition(|entry| !matches!(entry.kind, Kind::File | Kind::Folder))
    }

    fn definition() -> Definition {
        use crate::dictionary::{Group, Sense};
        Definition {
            word: "report".into(),
            groups: vec![Group {
                part: "noun",
                word: "report".into(),
                senses: vec![Sense {
                    meaning: "an account".into(),
                    examples: Vec::new(),
                    synonyms: Vec::new(),
                }],
            }],
        }
    }

    #[test]
    fn recognises_commands() {
        assert_eq!(Query::parse("  "), Query::Empty);
        assert_eq!(Query::parse("Define  cat "), Query::Define("cat"));
        assert_eq!(Query::parse("IN: tax 2026"), Query::Contents("tax 2026"));
        assert_eq!(Query::parse("define"), Query::General("define"));
        assert_eq!(Query::parse("é"), Query::General("é"));
        assert_eq!(Query::parse("ice cream").word(), Some("ice cream"));
        assert_eq!(Query::parse("v2.txt").word(), None);
        assert!(Query::parse("6*7").content_search(true).is_none());
        assert!(Query::parse("ab").content_search(true).is_none());
        assert!(Query::parse("in:ab").content_search(true).is_some());
        assert!(Query::parse("define cat").content_search(true).is_none());
        assert!(Query::parse("report").content_search(false).is_none());
        assert!(Query::parse("in:report").content_search(false).is_some());
    }

    #[test]
    fn mixes_in_content_matches_and_definitions() {
        let names: Vec<Entry> = (0..30)
            .map(|i| app(&format!("Report app {i}")))
            .chain([file("C:\\docs\\report")])
            .collect();
        let found = Contents::Found(vec![
            file("C:\\DOCS\\report"),
            file("C:\\docs\\a.pdf"),
            file("C:\\docs\\b.pdf"),
            file("C:\\docs\\c.pdf"),
        ]);
        let word = definition();
        let history = History::default();
        let rows = with_extras("report", &names, &history, &settings(), Some(&word), &found);
        assert_eq!(rows.len(), ROWS);
        let sections: Vec<&str> = rows.iter().map(|r| r.section).collect();
        assert_eq!(sections[0], "Top Hit");
        assert_eq!(sections[ROWS - 3..], ["Inside Files", "Definition", "Web"]);
        assert_eq!(
            rows[ROWS - 2].entry.detail(&crate::strings::ENGLISH),
            "(noun) an account"
        );
        // A file listed by name is not repeated.
        let listed = rows
            .iter()
            .filter(|r| r.entry.target.eq_ignore_ascii_case("C:\\docs\\report"))
            .count();
        assert_eq!(listed, 1);
    }

    #[test]
    fn definition_and_content_modes() {
        let none: [Entry; 0] = [];
        let history = History::default();
        let word = definition();
        let pending = Contents::Pending;
        let rows = with_extras(
            "define report",
            &none,
            &history,
            &settings(),
            Some(&word),
            &pending,
        );
        assert_eq!(rows[0].entry.kind, Kind::FullDefinition);
        assert!(rows[0].entry.target.contains("1. an account"));
        let rows = search("define qzx", &none, &history, &settings());
        assert_eq!(rows[0].entry.kind, Kind::Notice);

        let rows = search("in:tax", &none, &history, &settings());
        assert_eq!(rows[0].entry.name, "Searching inside files\u{2026}");
        let found = Contents::Found((0..30).map(|i| file(&format!("C:\\{i}.txt"))).collect());
        let rows = with_extras("in:tax", &none, &history, &settings(), None, &found);
        assert_eq!(rows.len(), ROWS);
        assert!(rows.iter().all(|r| r.entry.kind == Kind::File));
    }

    fn app(name: &str) -> Entry {
        Entry::new(Kind::App, name, format!("shell:AppsFolder\\{name}"))
    }

    fn file(path: &str) -> Entry {
        let name = path.rsplit('\\').next().unwrap();
        Entry::new(Kind::File, name, path)
    }

    fn top(query: &str, entries: &[Entry]) -> String {
        search(query, entries, &History::default(), &settings())[0]
            .entry
            .name
            .clone()
    }

    #[test]
    fn matches_prefixes_words_initials_and_typos() {
        let apps = [
            app("Visual Studio Code"),
            app("OneNote"),
            app("Notepad"),
            app("Calculator"),
        ];
        assert_eq!(top("note", &apps), "Notepad");
        assert_eq!(top("studio", &apps), "Visual Studio Code");
        assert_eq!(top("vsc", &apps), "Visual Studio Code");
        assert_eq!(top("onenote", &apps), "OneNote");
        assert_eq!(top("calcltr", &apps), "Calculator");
        assert_eq!(top("visual code", &apps), "Visual Studio Code");
    }

    #[test]
    fn punctuation_in_names_is_optional() {
        let entries = [
            app("libusb-win32 Filter Wizard"),
            Entry::new(Kind::Setting, "Wi-Fi", "ms-settings:network-wifi"),
            app("7-Zip File Manager"),
        ];
        assert_eq!(top("wifi", &entries), "Wi-Fi");
        assert_eq!(top("7zip", &entries), "7-Zip File Manager");
        let none = search("++", &entries, &History::default(), &settings());
        assert_eq!(none.len(), 1);
    }

    #[test]
    fn apps_outrank_files_and_uninstallers_sink() {
        let entries = [
            file("C:\\Users\\me\\Documents\\steam.txt"),
            app("Uninstall Steam"),
            app("Steam"),
        ];
        let rows = search("steam", &entries, &History::default(), &settings());
        assert_eq!(rows[0].entry.name, "Steam");
        assert_eq!(rows[1].entry.name, "Uninstall Steam");
        assert_eq!(top("uninstall", &entries), "Uninstall Steam");
    }

    #[test]
    fn history_changes_the_top_hit() {
        let apps = [app("Paint"), app("PowerPoint")];
        let mut history = History::default();
        assert_eq!(
            search("p", &apps, &history, &settings())[0].entry.name,
            "Paint"
        );
        history.record("p", &apps[1].target, 1);
        assert_eq!(
            search("p", &apps, &history, &settings())[0].entry.name,
            "PowerPoint"
        );
    }

    #[test]
    fn result_count_is_capped_and_web_search_is_last() {
        let mut entries: Vec<Entry> = (0..30).map(|i| app(&format!("Report app {i}"))).collect();
        entries.extend((0..30).map(|i| file(&format!("C:\\docs\\report {i}.pdf"))));
        let rows = search("report", &entries, &History::default(), &settings());
        assert_eq!(rows.len(), ROWS);
        assert!(rows.iter().any(|r| r.section == "Documents"));
        assert_eq!(rows.last().unwrap().entry.kind, Kind::Web);
    }

    #[test]
    fn calculator_urls_and_empty_input() {
        let none: [Entry; 0] = [];
        let history = History::default();
        assert!(search("   ", &none, &history, &settings()).is_empty());
        assert_eq!(top("6*7", &none), "= 42");
        let rows = search("github.com", &none, &history, &settings());
        assert_eq!(rows[0].entry.target, "https://github.com");
        let rows = search("notes.txt", &none, &history, &settings());
        assert_eq!(rows.len(), 1);
        let rows = search("a b&c", &none, &history, &settings());
        assert_eq!(rows[0].entry.target, "https://example.com/?q=a%20b%26c");
    }

    #[test]
    fn settings_hide_kinds_of_result() {
        let entries = [
            app("Report Maker"),
            file("C:\\report.txt"),
            Entry::new(Kind::Setting, "Report settings", "ms-settings:x"),
            Entry::new(Kind::Setting, "Report window", "muelle:search-settings"),
        ];
        let mut config = settings();
        config.show_apps = false;
        config.show_system_settings = false;
        config.show_web_search = false;
        config.show_definitions = false;
        config.show_contents = false;
        let word = definition();
        let found = Contents::Found(vec![file("C:\\other.pdf")]);
        let history = History::default();
        let rows = with_extras("report", &entries, &history, &config, Some(&word), &found);
        let names: Vec<&str> = rows.iter().map(|r| r.entry.name.as_str()).collect();
        assert_eq!(names, ["report.txt", "Report window"]);

        config.show_calculator = false;
        config.show_addresses = false;
        assert!(search("6*7", &entries, &history, &config).is_empty());
        assert!(search("github.com", &entries, &history, &config).is_empty());
        // Asking for a definition still works.
        let pending = Contents::Pending;
        let rows = with_extras(
            "define report",
            &[],
            &history,
            &config,
            Some(&word),
            &pending,
        );
        assert_eq!(rows.len(), 1);
    }

    #[test]
    fn keywords_search_one_site() {
        let history = History::default();
        let mut config = settings();
        let rows = search("YT lofi beats", &[], &history, &config);
        assert_eq!(rows[0].section, "Quick Search");
        assert_eq!(
            rows[0].entry.target,
            "https://www.youtube.com/results?search_query=lofi%20beats"
        );
        assert_eq!(search("yt ", &[], &history, &config).len(), 1);
        config.keywords_enabled = false;
        assert_eq!(search("yt lofi", &[], &history, &config)[0].section, "Web");
    }

    #[test]
    fn narrows_to_a_category() {
        let entries = [app("Report Maker"), file("C:\\docs\\report.txt")];
        let history = History::default();
        let found = Contents::Found(vec![file("C:\\docs\\other.pdf")]);
        let narrowed = |kind| {
            let extras = Extras {
                definition: None,
                has_dictionary: true,
                contents: &found,
                max_rows: ROWS,
                strings: &crate::strings::ENGLISH,
            };
            let (apps, files) = split(&entries);
            let entries = Entries {
                apps: &apps,
                files: &files,
                narrowing: &mut Narrowing::default(),
            };
            super::search(
                "report",
                entries,
                &history,
                &settings(),
                &extras,
                Some(kind),
            )
        };
        let names: Vec<String> = narrowed(Kind::File)
            .into_iter()
            .map(|r| r.entry.name)
            .collect();
        assert_eq!(names, ["report.txt", "other.pdf"]);
        let none = narrowed(Kind::Folder);
        assert_eq!(none.len(), 1);
        assert_eq!(none[0].entry.kind, Kind::Notice);
    }

    #[test]
    fn shows_quick_keys() {
        let apps = [app("Visual Studio Code")];
        let mut history = History::default();
        let key = |text: &str, history: &History| {
            search(text, &apps, history, &settings())[0].badge.clone()
        };
        assert_eq!(key("vs", &history).as_deref(), Some("vsc"));
        assert_eq!(key("visual", &history), None);
        history.record("vis", &apps[0].target, 1);
        assert_eq!(key("vis", &history).as_deref(), Some("vis"));
        let rows = search("yt cats", &apps, &history, &settings());
        assert_eq!(rows[0].badge.as_deref(), Some("yt"));
    }

    #[test]
    fn handles_non_ascii_names() {
        let apps = [app("Éditeur Été"), app("日本語 アプリ")];
        assert_eq!(top("été", &apps), "Éditeur Été");
        assert_eq!(top("アプリ", &apps), "日本語 アプリ");
    }

    #[test]
    fn bounded_top_k_preserves_exact_ordering_on_large_index() {
        let mut entries: Vec<Entry> = (0..25_000)
            .map(|i| file(&format!("C:\\docs\\folder\\alpha_{i:05}.txt")))
            .collect();
        entries.push(file("C:\\a.txt"));
        entries.push(app("Alpha"));
        entries.push(app("Alpha Beta"));
        let rows = search("a", &entries, &History::default(), &settings());
        // 1 Top Hit (Alpha) + 1 remaining App + 5 Files (section cap) + 1 Web = 8 rows.
        assert_eq!(rows.len(), 8);
        assert_eq!(rows[0].entry.name, "Alpha");
        assert_eq!(rows[1].entry.name, "Alpha Beta");
        assert_eq!(rows[2].entry.name, "a.txt");
    }

    #[test]
    fn narrowing_finds_what_a_full_search_finds() {
        let files: Vec<Entry> = [
            "C:\\docs\\Report 2024.pdf",
            "C:\\docs\\annual-report.docx",
            "C:\\docs\\RePort_final.txt",
            "C:\\docs\\repository",
            "C:\\docs\\Wi-Fi notes.txt",
            "C:\\docs\\wifi.txt",
            "C:\\docs\\my rep notes.md",
            "C:\\docs\\xrep-ab.md",
            "C:\\docs\\Résumé été.txt",
            "C:\\docs\\VisualStudioCode.lnk",
        ]
        .iter()
        .map(|path| file(path))
        .chain([app("Report Maker"), app("Visual Studio Code")])
        .collect();
        let apps = [app("Notepad")];
        let history = History::default();
        let extras = Extras {
            definition: None,
            has_dictionary: true,
            contents: &Contents::Pending,
            max_rows: ROWS,
            strings: &crate::strings::ENGLISH,
        };
        let mut narrowing = Narrowing::default();
        let names = |rows: Vec<Row>| -> Vec<String> {
            rows.into_iter().map(|row| row.entry.target).collect()
        };
        // Typed, deleted back, retyped otherwise, and in another category.
        let typed = [
            "r", "re", "rep", "repo", "repor", "report", "repor", "rep", "rep ", "rep n", "rep no",
            "re", "r", "", "w", "wi", "wi-", "wi-f", "wif", "wifi", "v", "vs", "vsc", "vscode",
            "vis", "visu", "r", "ré", "résu", "x", "xr", "xrep", "xrep ab",
        ];
        for only in [None, Some(Kind::File), Some(Kind::App)] {
            for text in typed {
                let narrowed = Entries {
                    apps: &apps,
                    files: &files,
                    narrowing: &mut narrowing,
                };
                let narrowed = super::search(text, narrowed, &history, &settings(), &extras, only);
                let whole = Entries {
                    apps: &apps,
                    files: &files,
                    narrowing: &mut Narrowing::default(),
                };
                let whole = super::search(text, whole, &history, &settings(), &extras, only);
                assert_eq!(names(narrowed), names(whole), "{text:?} in {only:?}");
            }
        }
    }
}
