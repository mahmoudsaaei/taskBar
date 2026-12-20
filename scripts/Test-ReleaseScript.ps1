# Offline tests for scripts/New-Release.ps1: no network, remote pushes, or GitHub calls.
$ErrorActionPreference = 'Stop'

$releaseScript = Join-Path $PSScriptRoot 'New-Release.ps1'
$root = Join-Path ([IO.Path]::GetTempPath()) "muelle-release-script-test-$([guid]::NewGuid())"

function Assert-Rejected([string]$Name, [scriptblock]$Action, [string]$Message) {
    try { & $Action | Out-Null }
    catch {
        if ($_.Exception.Message -notlike $Message) {
            throw "Unexpected error for '$Name': $($_.Exception.Message)"
        }
        Write-Host "PASS: $Name"
        return
    }
    throw "Failed to reject: $Name"
}

try {
    foreach ($script in @($releaseScript, $PSCommandPath)) {
        $tokens = $null; $errors = $null
        $null = [Management.Automation.Language.Parser]::ParseFile($script, [ref]$tokens, [ref]$errors)
        if ($errors) { throw ($errors | Out-String) }
    }
    Write-Host 'PASS: release scripts parse cleanly'

    . $releaseScript

    if ((Resolve-ReleaseVersion '0.1.35') -cne '0.1.35') { throw 'Plain version failed' }
    if ((Resolve-ReleaseVersion 'v0.1.35') -cne '0.1.35') { throw 'Prefixed version failed' }
    Assert-Rejected 'rejects prerelease tag' { Resolve-ReleaseVersion '0.1.35-rc.1' } '*Invalid stable version*'
    Assert-Rejected 'rejects two-part version' { Resolve-ReleaseVersion '0.1' } '*Invalid stable version*'
    Write-Host 'PASS: version validation accepts X.Y.Z and vX.Y.Z'

    New-Item -ItemType Directory -Path $root | Out-Null
    $changelog = Join-Path $root 'CHANGELOG.md'
    Set-Content -LiteralPath $changelog -Encoding UTF8 -Value @'
# Changelog

## [Unreleased]

### English

- Pending item.
'@
    Assert-Rejected 'rejects missing version heading' {
        Assert-ChangelogSection -ChangelogPath $changelog -ReleaseVersion '0.1.35'
    } '*has no*0.1.35*section*'

    Set-Content -LiteralPath $changelog -Encoding UTF8 -Value @'
# Changelog

## [0.1.35]

### English

- Added feature.
'@
    Assert-Rejected 'rejects missing Spanish section' {
        Assert-ChangelogSection -ChangelogPath $changelog -ReleaseVersion '0.1.35'
    } "*both '### English' and '### Español'*"

    Set-Content -LiteralPath $changelog -Encoding UTF8 -Value @'
# Changelog

## [0.1.35]

### English

- Added feature.

### Español

- Se añadió función.
'@
    $null = Assert-ChangelogSection -ChangelogPath $changelog -ReleaseVersion '0.1.35'
    Write-Host 'PASS: changelog section requires both English and Spanish notes'

    $cargoToml = Join-Path $root 'Cargo.toml'
    Set-Content -LiteralPath $cargoToml -Encoding UTF8 -Value @'
[workspace]
members = ["apps/dock"]

[workspace.package]
version = "0.1.34"
edition = "2024"

[workspace.dependencies]
anyhow = "1"
'@
    if (-not (Update-WorkspaceVersion -CargoTomlPath $cargoToml -ReleaseVersion '0.1.35')) {
        throw 'Expected Cargo.toml update'
    }
    if (Update-WorkspaceVersion -CargoTomlPath $cargoToml -ReleaseVersion '0.1.35') {
        throw 'Second update should be idempotent'
    }
    if ((Get-Content -LiteralPath $cargoToml -Raw) -notmatch 'version = "0\.1\.35"') {
        throw 'Cargo.toml did not update to 0.1.35'
    }
    Write-Host 'PASS: Cargo.toml workspace version updates cleanly and idempotently'

    $completeAssets = Get-ExpectedReleaseAssets -ReleaseVersion '0.1.35' | ForEach-Object {
        [pscustomobject]@{ name = $_; size = 1024 }
    }
    Assert-DraftReleaseReady -Release ([pscustomobject]@{
        isDraft = $true; tagName = 'v0.1.35'; url = 'https://example.invalid/draft'; assets = $completeAssets
    }) -ReleaseVersion '0.1.35'
    Assert-Rejected 'rejects already published release' {
        Assert-DraftReleaseReady -Release ([pscustomobject]@{
            isDraft = $false; tagName = 'v0.1.35'; url = 'https://example.invalid/pub'; assets = $completeAssets
        }) -ReleaseVersion '0.1.35'
    } '*already published*'
    Assert-Rejected 'rejects incomplete draft assets' {
        Assert-DraftReleaseReady -Release ([pscustomobject]@{
            isDraft = $true; tagName = 'v0.1.35'; url = 'https://example.invalid/draft'; assets = @($completeAssets[0..2])
        }) -ReleaseVersion '0.1.35'
    } '*missing required assets*'
    Write-Host 'PASS: draft verification enforces draft state and all 5 assets'

    # End-to-end -DryRun check in an isolated git repository.
    $repo = Join-Path $root 'repo'
    New-Item -ItemType Directory -Path $repo | Out-Null
    $null = Invoke-Capture -FilePath 'git' -Arguments @('-C', $repo, 'init', '-b', 'main')
    $null = Invoke-Capture -FilePath 'git' -Arguments @('-C', $repo, 'config', 'user.name', 'Test')
    $null = Invoke-Capture -FilePath 'git' -Arguments @('-C', $repo, 'config', 'user.email', 'test@example.invalid')
    $null = Invoke-Capture -FilePath 'git' -Arguments @('-C', $repo, 'config', 'core.autocrlf', 'false')
    Copy-Item -LiteralPath $cargoToml -Destination (Join-Path $repo 'Cargo.toml')
    Copy-Item -LiteralPath $changelog -Destination (Join-Path $repo 'CHANGELOG.md')
    Set-Content -LiteralPath (Join-Path $repo 'Cargo.lock') -Value '# lock'
    $null = Invoke-Capture -FilePath 'git' -Arguments @('-C', $repo, 'add', '.')
    $null = Invoke-Capture -FilePath 'git' -Arguments @('-C', $repo, 'commit', '-m', 'init')

    Set-Content -LiteralPath (Join-Path $repo 'unrelated.txt') -Value 'dirty'
    Assert-Rejected 'blocks unrelated dirty files' {
        & $releaseScript -Version '0.1.35' -RepoRoot $repo -SkipChecks -DryRun
    } '*uncommitted changes outside release files*'
    Remove-Item -LiteralPath (Join-Path $repo 'unrelated.txt')

    & $releaseScript -Version '0.1.35' -RepoRoot $repo -SkipChecks -DryRun | Out-Null
    if ((Invoke-Capture -FilePath 'git' -Arguments @('-C', $repo, 'tag', '-l', 'v0.1.35')).Output) {
        throw 'DryRun must not create tags'
    }
    Write-Host 'PASS: DryRun validates repository state without creating commits or tags'
}
finally {
    if (Test-Path -LiteralPath $root) {
        Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue
    }
}
