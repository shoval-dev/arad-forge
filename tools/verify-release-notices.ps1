param(
    [Parameter(Mandatory)]
    [string] $Directory,
    [switch] $WithOpenCC
)

$ErrorActionPreference = 'Stop'
$required = @('README.md', 'LICENSE', 'third-party/DEPENDENCIES.txt')
$required += @('LICENSE-MIT', 'LICENSE-APACHE', 'LICENSE.chromium', 'AUTHORS', 'SOURCE.txt') |
    ForEach-Object { "third-party/accesskit/$_" }
if ($WithOpenCC) { $required += 'third-party/opencc/LICENSE', 'third-party/opencc/README.md' }
foreach ($file in $required) {
    $path = Join-Path $Directory $file
    if (-not (Test-Path -LiteralPath $path -PathType Leaf) -or (Get-Item -LiteralPath $path).Length -eq 0) {
        throw "Missing or empty release file: $file"
    }
}

$cpui = @(Get-ChildItem -LiteralPath (Join-Path $Directory 'third-party') -Directory |
    Where-Object Name -Match '^cpui-[0-9]')
if ($cpui.Count -eq 0) { throw 'Missing cpui notices' }
foreach ($dir in $cpui) {
    foreach ($pattern in @('^LICENSE', '^NOTICE')) {
        if (-not (Get-ChildItem -LiteralPath $dir.FullName -Recurse -File |
            Where-Object { $_.Name -match $pattern -and $_.Length -gt 0 })) {
            throw "Missing or empty cpui file matching $pattern"
        }
    }
}
