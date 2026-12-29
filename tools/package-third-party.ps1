# Collect upstream license and attribution files from the locked Cargo sources.
param(
    [ValidateSet('x86_64-pc-windows-msvc', 'x86_64-unknown-linux-gnu', 'x86_64-unknown-linux-musl')]
    [string] $Target = 'x86_64-pc-windows-msvc',
    [string] $Destination = 'dist/third-party'
)

$ErrorActionPreference = 'Stop'
$metadata = cargo metadata --locked --format-version 1 --filter-platform $Target
if ($LASTEXITCODE -ne 0) { throw 'cargo metadata failed' }
$graph = $metadata | ConvertFrom-Json
$dest = $Destination
New-Item -ItemType Directory -Force $dest | Out-Null
# AccessKit's published crates omit the workspace license files. These files
# are vendored from the corresponding upstream release tags. These tags
# have identical license and author files; update this map and the files
# together when upgrading. Fail closed on a version change.
$accesskitVersions = @{
    'accesskit' = '0.25.2'
    'accesskit_consumer' = '0.39.3'
    'accesskit_winit' = '0.34.3'
}
if ($Target -eq 'x86_64-pc-windows-msvc') {
    $accesskitVersions['accesskit_windows'] = '0.35.3'
} else {
    $accesskitVersions['accesskit_unix'] = '0.24.2'
    $accesskitVersions['accesskit_atspi_common'] = '0.21.2'
    # The non-Windows binary embeds tables derived from OpenCC.
    $openccDest = Join-Path $dest 'opencc'
    New-Item -ItemType Directory -Force $openccDest | Out-Null
    Copy-Item -LiteralPath 'third-party/opencc/LICENSE','third-party/opencc/README.md' -Destination $openccDest
}
$accesskitFiles = @('LICENSE-MIT', 'LICENSE-APACHE', 'LICENSE.chromium', 'AUTHORS')
$accesskitRoot = Join-Path (Get-Location) 'third-party/accesskit'
foreach ($name in $accesskitVersions.Keys) {
    $matches = @($graph.packages | Where-Object { $_.name -eq $name })
    if ($matches.Count -ne 1 -or $matches[0].version -ne $accesskitVersions[$name]) {
        throw "AccessKit license mapping out of date for $name; update vendored upstream licenses and version map"
    }
}
foreach ($file in $accesskitFiles) {
    $path = Join-Path $accesskitRoot $file
    if (-not (Test-Path -LiteralPath $path -PathType Leaf) -or (Get-Item -LiteralPath $path).Length -eq 0) {
        throw "Missing or empty AccessKit license/attribution: $file"
    }
}
$accesskitDest = Join-Path $dest 'accesskit'
New-Item -ItemType Directory -Force $accesskitDest | Out-Null
foreach ($file in $accesskitFiles) {
    Copy-Item -LiteralPath (Join-Path $accesskitRoot $file) -Destination $accesskitDest
}
@(
    'AccessKit upstream license and attribution files:'
    'https://github.com/AccessKit/accesskit'
    $accesskitVersions.Keys | Sort-Object | ForEach-Object { "$_-v$($accesskitVersions[$_])" }
) | Set-Content -Encoding utf8 (Join-Path $accesskitDest 'SOURCE.txt')
# Collect notices for other resolved packages.
$index = @()
foreach ($pkg in $graph.packages) {
    if (-not $pkg.source -or $pkg.name -in $accesskitVersions.Keys) { continue }
    $root = Split-Path $pkg.manifest_path
    $folder = Join-Path $dest ($pkg.name + '-' + $pkg.version)
    $files = @(Get-ChildItem -LiteralPath $root -Recurse -File | Where-Object {
        $_.Name -match '^(LICENSE|LICENCE|COPYING|NOTICE|COPYRIGHT|UNLICENSE)([._-].*)?$'
    })
    if ($pkg.license_file) { $files += Get-Item -LiteralPath (Join-Path $root $pkg.license_file) }
    $files = @($files | Sort-Object FullName -Unique)
    if ($pkg.name -eq 'cpui') {
        if (-not ($files | Where-Object Name -Match '^LICENSE') -or
            -not ($files | Where-Object Name -Match '^NOTICE')) { throw "Missing license or NOTICE for cpui" }
    }
    foreach ($file in $files) {
        $relative = [IO.Path]::GetRelativePath($root, $file.FullName)
        $outputFile = Join-Path $folder $relative
        New-Item -ItemType Directory -Force (Split-Path $outputFile) | Out-Null
        Copy-Item -LiteralPath $file.FullName -Destination $outputFile
    }
    $index += "$($pkg.name) $($pkg.version) | $($pkg.license) | $($pkg.repository)"
}
$index | Set-Content -Encoding utf8 (Join-Path $dest 'DEPENDENCIES.txt')
