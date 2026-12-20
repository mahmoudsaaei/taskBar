# Read-only preflight. Fail locally before uploading mismatched release bytes.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidatePattern('\A(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)\z')][string]$Version,
    [Parameter(Mandatory)][string[]]$Path
)
$ErrorActionPreference = 'Stop'
foreach ($file in $Path) {
    $item = Get-Item -LiteralPath $file -ErrorAction Stop
    $metadata = $item.VersionInfo
    if ($metadata.ProductName -cne 'Muelle' -or $metadata.ProductVersion -cne $Version) {
        throw "Signing metadata mismatch for $($item.Name): expected Muelle $Version; found '$($metadata.ProductName)' '$($metadata.ProductVersion)'."
    }
    Write-Host "Verified signing metadata: $($item.Name), Muelle $Version"
}
