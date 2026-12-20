# Compiles a silent, owned NSIS fixture. It only writes inside its temporary
# directory, never installs Muelle or reads/writes the user's configuration.
$ErrorActionPreference = 'Stop'
$installer = Join-Path $PSScriptRoot '../apps/settings/src-tauri/installer'
$template = Get-Content (Join-Path $installer 'installer.nsi') -Raw
$hooks = Get-Content (Join-Path $installer 'hooks.nsh') -Raw
if (-not $template.Contains('Page custom MuellePrivacyPage MuellePrivacyLeave') -or
    $hooks.IndexOf('Call MuelleApplyPrivacyPreferences') -lt 0 -or
    $hooks.IndexOf('nsis_tauri_utils::RunAsUser') -lt 0 -or
    $hooks.IndexOf('Call MuelleApplyPrivacyPreferences') -gt $hooks.IndexOf('nsis_tauri_utils::RunAsUser')) { throw 'Privacy choices must be offered and saved before the Dock starts.' }
$compiler = Join-Path $env:LOCALAPPDATA 'tauri/NSIS/makensis.exe'
if (-not (Test-Path -LiteralPath $compiler)) {
    $command = Get-Command makensis -ErrorAction SilentlyContinue
    if (-not $command) { Write-Host 'SKIP: NSIS unavailable; source contract passed'; exit 0 }
    $compiler = $command.Source
}
$root = Join-Path ([IO.Path]::GetTempPath()) ('muelle-privacy-test-' + [guid]::NewGuid())
New-Item -ItemType Directory -Path (Join-Path $root 'existing') -Force | Out-Null
$existing = Join-Path $root 'existing/config.json'
$original = '{"checkUpdates":true,"aiUsage":true,"language":"es","custom":"conservar"}'
Set-Content -LiteralPath $existing -Value $original -Encoding utf8NoBOM -NoNewline
Set-Content -LiteralPath (Join-Path $root 'blocked') -Value 'not a directory' -Encoding ascii
try {
    $fixture = @'
Unicode true
RequestExecutionLevel user
SilentInstall silent
!include MUI2.nsh
!include LogicLib.nsh
!include "__PREFERENCES__"
Var PassiveMode
Var UpdateMode
!include "__PAGE__"
Page custom MuellePrivacyPage MuellePrivacyLeave
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "Spanish"
!insertmacro MUI_LANGUAGE "French"
Name "Muelle privacy test"
OutFile "__OUTPUT__"
Function .onInit
  SetSilent silent
  StrCpy $PassiveMode 1
  StrCpy $UpdateMode 0
FunctionEnd
Section
  Push "__ROOT__\fresh"
  Call MuelleApplyPrivacyPreferences
  IfErrors failure
  Push "__ROOT__\existing"
  Call MuelleApplyPrivacyPreferences
  IfErrors failure
  Push "__ROOT__\blocked"
  Call MuelleApplyPrivacyPreferences
  IfErrors expected_failure
failure:
  SetErrorLevel 12
  Goto done
expected_failure:
  SetErrorLevel 0
done:
SectionEnd
'@
    $binary = Join-Path $root 'privacy-test.exe'
    $fixture = $fixture.Replace('__PREFERENCES__', (Join-Path $installer 'privacy-preferences.nsh')).
        Replace('__PAGE__', (Join-Path $installer 'privacy-page.nsh')).Replace('__OUTPUT__', $binary).Replace('__ROOT__', $root)
    $source = Join-Path $root 'fixture.nsi'
    Set-Content -LiteralPath $source -Value $fixture -Encoding utf8NoBOM
    & $compiler /V2 $source
    if ($LASTEXITCODE) { throw 'Privacy installer UI/fixture compilation failed.' }
    $process = Start-Process -FilePath $binary -WindowStyle Hidden -PassThru
    if (-not $process.WaitForExit(20000)) {
        $process.Kill()
        $process.WaitForExit(3000) | Out-Null
        throw 'Privacy fixture exceeded its execution deadline.'
    }
    if ($process.ExitCode) { throw "Privacy preference persistence failed (exit $($process.ExitCode))." }
    $fresh = Get-Content (Join-Path $root 'fresh/config.json') -Raw | ConvertFrom-Json
    if ($fresh.checkUpdates -ne $false -or $fresh.aiUsage -ne $false -or $fresh.weather -ne $false) { throw 'Fresh configuration did not disable optional background connections.' }
    if ([IO.File]::ReadAllText($existing) -cne $original) { throw 'An existing user configuration was modified.' }
    if (Test-Path -LiteralPath (Join-Path $root 'blocked/config.json')) { throw 'Blocked destination was not rejected.' }
    Write-Host 'PASS: privacy UI compiles in three languages; fresh opt-out is valid UTF-8 JSON; existing config is unchanged; write failure is reported'
} finally {
    $resolved = [IO.Path]::GetFullPath($root)
    $tempRoot = [IO.Path]::GetFullPath([IO.Path]::GetTempPath())
    if (-not $resolved.StartsWith($tempRoot, [StringComparison]::OrdinalIgnoreCase) -or
        [IO.Path]::GetFileName($resolved) -notlike 'muelle-privacy-test-*') { throw 'Refusing to remove an unexpected test directory.' }
    Remove-Item -LiteralPath $resolved -Recurse -Force
}
