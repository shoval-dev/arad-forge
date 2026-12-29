param(
    [Parameter(Mandatory)]
    [ValidateSet('windows-x64', 'linux-x64', 'linux-x64-musl')]
    [string] $Platform,
    [string] $Tag,
    [string] $Commit
)

$ErrorActionPreference = 'Stop'
$metadata = cargo metadata --locked --no-deps --format-version 1 | ConvertFrom-Json
if ($LASTEXITCODE -ne 0) { throw 'cargo metadata failed' }
$version = ($metadata.packages | Where-Object name -eq 'arad-forge').version
if (!$version) { throw 'Missing arad-forge package version' }

if ($Tag) {
    if ($Tag -cnotmatch "^v$([regex]::Escape($version))(-[0-9A-Za-z]+([.-][0-9A-Za-z]+)*)?$") {
        throw "Expected a release tag for v$version, optionally followed by a suffix such as -hotfix.1"
    }
    $label = $Tag
} else {
    if ($Commit -cnotmatch '^[0-9a-f]{40}$') { throw 'Expected a full Git commit SHA for a validation build' }
    $label = "v$version-$($Commit.Substring(0, 12))"
}
$extension = if ($Platform -eq 'windows-x64') { 'zip' } else { 'tar.gz' }
"arad-forge-$($Platform.ToLowerInvariant())-$label.$extension"
