# Prepare, tag, and push a Muelle release (leaving the GitHub release as a
# draft for manual review), or approve and publish a verified draft release.
#
# Usage:
#   ./scripts/New-Release.ps1 0.1.35            # bump, verify, commit, tag, push
#   ./scripts/New-Release.ps1 0.1.35 -DryRun    # validate and preview without git writes
#   ./scripts/New-Release.ps1 0.1.35 -Publish   # verify draft assets and publish after confirmation
[CmdletBinding()]
param(
    [Parameter(Position = 0)][string]$Version = '',
    [switch]$Publish,
    [switch]$DryRun,
    [switch]$SkipChecks,
    [switch]$AllowBranch,
    [string]$Remote = 'origin',
    [string]$RepoRoot = ''
)

$ErrorActionPreference = 'Stop'

function Resolve-ReleaseVersion {
    param([Parameter(Mandatory)][string]$RawVersion)
    $trimmed = $RawVersion.Trim()
    if ($trimmed.StartsWith('v', [System.StringComparison]::Ordinal)) {
        $trimmed = $trimmed.Substring(1)
    }
    if ($trimmed -cnotmatch '\A(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)\z') {
        throw "Invalid stable version '$RawVersion'. Use semantic version X.Y.Z (for example 0.1.35)."
    }
    return $trimmed
}

function Assert-ChangelogSection {
    param(
        [Parameter(Mandatory)][string]$ChangelogPath,
        [Parameter(Mandatory)][string]$ReleaseVersion
    )
    if (-not (Test-Path -LiteralPath $ChangelogPath)) {
        throw "Missing CHANGELOG.md at $ChangelogPath."
    }
    $lines = @(Get-Content -LiteralPath $ChangelogPath)
    $heading = "## [$ReleaseVersion]"
    $start = [array]::IndexOf($lines, $heading)
    if ($start -lt 0) {
        $hasUnreleased = [array]::IndexOf($lines, '## [Unreleased]') -ge 0
        if ($hasUnreleased) {
            throw "CHANGELOG.md has no '$heading' section yet. Review '## [Unreleased]' and rename it to '$heading' first."
        }
        throw "CHANGELOG.md has no '$heading' section."
    }
    $rest = if ($start + 1 -lt $lines.Count) { @($lines[($start + 1)..($lines.Count - 1)]) } else { @() }
    $nextHeading = $rest | Select-String -Pattern '^## \[' | Select-Object -First 1
    $section = if ($nextHeading) {
        if ($nextHeading.LineNumber -le 1) { @() } else { @($rest[0..($nextHeading.LineNumber - 2)]) }
    } else {
        $rest
    }
    $english = ($section | Where-Object { $_ -ceq '### English' }).Count -gt 0
    $spanish = ($section | Where-Object { $_ -ceq '### Español' }).Count -gt 0
    $bullets = @($section | Where-Object { $_ -match '^\s*-\s+\S' })
    if (-not $english -or -not $spanish) {
        throw "CHANGELOG.md section '$heading' must contain both '### English' and '### Español' headings."
    }
    if ($bullets.Count -lt 2) {
        throw "CHANGELOG.md section '$heading' must list release notes under both languages."
    }
    return $section
}

function Update-WorkspaceVersion {
    param(
        [Parameter(Mandatory)][string]$CargoTomlPath,
        [Parameter(Mandatory)][string]$ReleaseVersion
    )
    if (-not (Test-Path -LiteralPath $CargoTomlPath)) {
        throw "Missing Cargo.toml at $CargoTomlPath."
    }
    $content = [System.IO.File]::ReadAllText($CargoTomlPath)
    $pattern = '(?ms)(\[workspace\.package\]\r?\n(?:[^\[]*?^\s*version\s*=\s*"))(?:[^"]+)(")'
    if ($content -notmatch $pattern) {
        throw "Could not find [workspace.package] version in $CargoTomlPath."
    }
    $updated = [regex]::Replace($content, $pattern, { param($m) $m.Groups[1].Value + $ReleaseVersion + $m.Groups[2].Value }, 1)
    if ($updated -cne $content) {
        $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
        [System.IO.File]::WriteAllText($CargoTomlPath, $updated, $utf8NoBom)
        return $true
    }
    return $false
}

function Get-ExpectedReleaseAssets {
    param([Parameter(Mandatory)][string]$ReleaseVersion)
    @(
        "Muelle_${ReleaseVersion}_x64-setup.exe"
        "Muelle_${ReleaseVersion}_x64-setup.exe.sig"
        'Muelle-Setup.exe'
        'latest.json'
        "Muelle_${ReleaseVersion}_sbom.cdx.json"
    )
}

function Assert-DraftReleaseReady {
    param(
        [Parameter(Mandatory)]$Release,
        [Parameter(Mandatory)][string]$ReleaseVersion
    )
    if (-not $Release.isDraft) {
        throw "Release $($Release.tagName) is already published ($($Release.url))."
    }
    $present = @($Release.assets | ForEach-Object { $_.name })
    $missing = @(Get-ExpectedReleaseAssets -ReleaseVersion $ReleaseVersion | Where-Object { $present -cnotcontains $_ })
    if ($missing.Count -gt 0) {
        throw "Draft release $($Release.tagName) is missing required assets: $($missing -join ', '). Wait for the Release workflow to finish."
    }
}

function Invoke-Checked {
    param(
        [Parameter(Mandatory)][string]$FilePath,
        [string[]]$Arguments = @(),
        [string]$WorkingDirectory = ''
    )
    if ($WorkingDirectory) { Push-Location -LiteralPath $WorkingDirectory }
    $previous = $ErrorActionPreference
    try {
        # Windows PowerShell 5.1 turns native stderr (e.g. git push output or
        # CRLF warnings) into terminating errors when ErrorActionPreference=Stop.
        $ErrorActionPreference = 'Continue'
        & $FilePath @Arguments
        if ($LASTEXITCODE -ne 0) {
            throw "Command failed ($LASTEXITCODE): $FilePath $($Arguments -join ' ')"
        }
    }
    finally {
        $ErrorActionPreference = $previous
        if ($WorkingDirectory) { Pop-Location }
    }
}

function Invoke-Capture {
    param(
        [Parameter(Mandatory)][string]$FilePath,
        [string[]]$Arguments = @(),
        [switch]$AllowNonZero
    )
    $previous = $ErrorActionPreference
    try {
        $ErrorActionPreference = 'Continue'
        $output = & $FilePath @Arguments 2>$null
        if (-not $AllowNonZero -and $LASTEXITCODE -ne 0) {
            throw "Command failed ($LASTEXITCODE): $FilePath $($Arguments -join ' ')"
        }
        return [pscustomobject]@{ ExitCode = $LASTEXITCODE; Output = $output }
    }
    finally {
        $ErrorActionPreference = $previous
    }
}

function Publish-DraftRelease {
    param(
        [Parameter(Mandatory)][string]$ReleaseVersion,
        [Parameter(Mandatory)][string]$Root,
        [switch]$PreviewOnly
    )
    if (-not (Get-Command gh -ErrorAction SilentlyContinue)) {
        throw 'GitHub CLI (gh) is required to publish a draft release.'
    }
    $tag = "v$ReleaseVersion"
    Push-Location -LiteralPath $Root
    try {
        $result = Invoke-Capture -FilePath 'gh' -Arguments @('release', 'view', $tag, '--json', 'isDraft,name,tagName,url,assets') -AllowNonZero
        if ($result.ExitCode -ne 0) {
            throw "Could not find release $tag on GitHub. Make sure the Release workflow has created the draft."
        }
        $release = ($result.Output -join "`n") | ConvertFrom-Json
        Assert-DraftReleaseReady -Release $release -ReleaseVersion $ReleaseVersion

        Write-Host ""
        Write-Host "Draft release ready to publish:" -ForegroundColor Cyan
        Write-Host "  Title : $($release.name)"
        Write-Host "  Tag   : $($release.tagName)"
        Write-Host "  URL   : $($release.url)"
        Write-Host "  Assets:"
        foreach ($asset in $release.assets) {
            $mb = [math]::Round($asset.size / 1MB, 2)
            Write-Host ("    - {0} ({1} MB)" -f $asset.name, $mb)
        }
        Write-Host ""
        Write-Host "Publishing makes this release live for the in-app updater, website download, and WinGet PR automation." -ForegroundColor Yellow

        if ($PreviewOnly) {
            Write-Host "[DryRun] Would run: gh release edit $tag --draft=false" -ForegroundColor Green
            return
        }

        $confirm = Read-Host "Type 'publish' to approve and publish $tag"
        if ($confirm -cne 'publish') {
            Write-Host "Cancelled. Release $tag remains a draft." -ForegroundColor Yellow
            return
        }

        Invoke-Checked -FilePath 'gh' -Arguments @('release', 'edit', $tag, '--draft=false')
        Write-Host "Published $($release.url)" -ForegroundColor Green
    }
    finally {
        Pop-Location
    }
}

function Start-Release {
    param(
        [Parameter(Mandatory)][string]$ReleaseVersion,
        [Parameter(Mandatory)][string]$Root,
        [string]$RemoteName,
        [switch]$AllowAnyBranch,
        [switch]$SkipLocalChecks,
        [switch]$PreviewOnly
    )
    $tag = "v$ReleaseVersion"
    $cargoToml = Join-Path $Root 'Cargo.toml'
    $changelog = Join-Path $Root 'CHANGELOG.md'

    $null = Assert-ChangelogSection -ChangelogPath $changelog -ReleaseVersion $ReleaseVersion

    $branch = ((Invoke-Capture -FilePath 'git' -Arguments @('-C', $Root, 'rev-parse', '--abbrev-ref', 'HEAD')).Output -join '').Trim()
    if (-not $AllowAnyBranch -and $branch -cne 'main') {
        throw "Releases must be cut from 'main' (current branch: '$branch'). Pass -AllowBranch to override."
    }

    # Allow only the release metadata files to be pre-edited; block unrelated dirty files.
    $allowedDirty = @('Cargo.toml', 'Cargo.lock', 'CHANGELOG.md')
    $statusLines = @((Invoke-Capture -FilePath 'git' -Arguments @('-C', $Root, 'status', '--porcelain')).Output)
    $unexpected = @()
    foreach ($line in $statusLines) {
        if (-not $line) { continue }
        $file = $line.Substring(3).Trim().Trim('"')
        if ($allowedDirty -cnotcontains $file) {
            $unexpected += $file
        }
    }
    if ($unexpected.Count -gt 0) {
        throw "Working tree has uncommitted changes outside release files: $($unexpected -join ', '). Commit or stash them first."
    }

    $localTag = Invoke-Capture -FilePath 'git' -Arguments @('-C', $Root, 'rev-parse', '-q', '--verify', "refs/tags/$tag") -AllowNonZero
    if ($localTag.ExitCode -eq 0) {
        throw "Local tag $tag already exists."
    }

    $remotes = @((Invoke-Capture -FilePath 'git' -Arguments @('-C', $Root, 'remote')).Output)
    if ($remotes -ccontains $RemoteName) {
        $remoteTag = Invoke-Capture -FilePath 'git' -Arguments @('-C', $Root, 'ls-remote', '--tags', $RemoteName, "refs/tags/$tag") -AllowNonZero
        if ($remoteTag.ExitCode -eq 0 -and $remoteTag.Output) {
            throw "Remote tag $tag already exists on '$RemoteName'."
        }
    }

    if (-not $SkipLocalChecks) {
        Write-Host 'Checking Rust formatting...' -ForegroundColor Cyan
        Invoke-Checked -FilePath 'cargo' -Arguments @('fmt', '--all', '--check') -WorkingDirectory $Root
    }

    if ($PreviewOnly) {
        Write-Host "[DryRun] Version : $ReleaseVersion (tag $tag)" -ForegroundColor Green
        Write-Host "[DryRun] Branch  : $branch -> $RemoteName" -ForegroundColor Green
        Write-Host "[DryRun] Would update Cargo.toml and Cargo.lock if needed" -ForegroundColor Green
        Write-Host "[DryRun] Would commit Cargo.toml, Cargo.lock, CHANGELOG.md as 'release $tag'" -ForegroundColor Green
        Write-Host "[DryRun] Would create annotated tag '$tag' and push '$branch' + '$tag' to '$RemoteName'" -ForegroundColor Green
        return
    }

    $changedCargo = Update-WorkspaceVersion -CargoTomlPath $cargoToml -ReleaseVersion $ReleaseVersion
    if ($changedCargo) {
        Write-Host "Updated Cargo.toml to $ReleaseVersion" -ForegroundColor Cyan
    }
    Write-Host 'Refreshing Cargo.lock...' -ForegroundColor Cyan
    Invoke-Checked -FilePath 'cargo' -Arguments @('update', '--workspace', '--offline') -WorkingDirectory $Root

    $metaRaw = (Invoke-Capture -FilePath 'cargo' -Arguments @('metadata', '--manifest-path', $cargoToml, '--format-version', '1', '--no-deps')).Output -join "`n"
    $meta = $metaRaw | ConvertFrom-Json
    $actualVersion = ($meta.packages | Where-Object { $_.name -eq 'muelle' } | Select-Object -ExpandProperty version)
    if ($actualVersion -cne $ReleaseVersion) {
        throw "Workspace version mismatch: expected $ReleaseVersion, found $actualVersion."
    }

    Invoke-Checked -FilePath 'git' -Arguments @('-C', $Root, 'add', 'Cargo.toml', 'Cargo.lock', 'CHANGELOG.md')
    $staged = @((Invoke-Capture -FilePath 'git' -Arguments @('-C', $Root, 'diff', '--cached', '--name-only')).Output | Where-Object { $_ })
    if ($staged.Count -gt 0) {
        Invoke-Checked -FilePath 'git' -Arguments @('-C', $Root, 'commit', '-m', "release $tag")
    } else {
        Write-Host "Release files already committed for $tag." -ForegroundColor Yellow
    }

    Invoke-Checked -FilePath 'git' -Arguments @('-C', $Root, 'tag', '-a', $tag, '-m', "Muelle $tag")
    Invoke-Checked -FilePath 'git' -Arguments @('-C', $Root, 'push', $RemoteName, $branch, $tag)

    Write-Host ""
    Write-Host "Pushed $branch and tag $tag to $RemoteName." -ForegroundColor Green
    Write-Host "Next steps:" -ForegroundColor Cyan
    Write-Host "  1. Approve the SignPath signing requests (binaries + installer) when the Release workflow pauses."
    Write-Host "  2. Once the draft release is ready, review and publish it with:"
    Write-Host "     ./scripts/New-Release.ps1 $ReleaseVersion -Publish"
}

if ($MyInvocation.InvocationName -ne '.') {
    if (-not $Version) {
        throw 'Specify a release version, for example: ./scripts/New-Release.ps1 0.1.35'
    }
    $resolvedRoot = if ($RepoRoot) { $RepoRoot } else { (Resolve-Path (Join-Path $PSScriptRoot '..')).Path }
    $normalizedVersion = Resolve-ReleaseVersion -RawVersion $Version
    if ($Publish) {
        Publish-DraftRelease -ReleaseVersion $normalizedVersion -Root $resolvedRoot -PreviewOnly:$DryRun
    } else {
        Start-Release -ReleaseVersion $normalizedVersion -Root $resolvedRoot -RemoteName $Remote `
            -AllowAnyBranch:$AllowBranch -SkipLocalChecks:$SkipChecks -PreviewOnly:$DryRun
    }
}
