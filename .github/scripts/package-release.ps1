param(
    [Parameter(Mandatory)]
    [ValidatePattern('^[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?$')]
    [string] $Version,

    [Parameter(Mandatory)]
    [uri] $SourceUrl,

    [string] $OutputDirectory = 'target\release-package'
)

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$output = (New-Item -ItemType Directory -Force -Path $OutputDirectory).FullName
$source = Join-Path $output 'SOURCE.txt'
"Corresponding source for Rusty's Panic Box $Version`: $SourceUrl" | Set-Content -LiteralPath $source -Encoding utf8

$license = Join-Path $root 'LICENSE'

# Each binary ships the notices of the crates compiled into it.
function New-Notices([string] $Crate, [string] $Name) {
    $directory = New-Item -ItemType Directory -Force -Path (Join-Path $output $Name)
    $path = Join-Path $directory.FullName 'THIRD-PARTY-LICENSES.txt'
    cargo about generate --locked --fail -c (Join-Path $root '.github\about.toml') -m (Join-Path $root "crates\$Crate\Cargo.toml") `
        -o $path (Join-Path $root '.github\about.hbs')
    if ($LASTEXITCODE -ne 0) { throw "cargo about failed for $Crate" }
    $path
}
$pluginNotices = New-Notices 'panicbox' 'notices-plugin'
$cliNotices = New-Notices 'panicbox-cli' 'notices-cli'

# The plugin and the optional CLI ship separately so mod managers installing the main file never handle an executable.
$packages = [ordered]@{
    "Panicbox-$Version-windows-x64.zip"     = @((Join-Path $root 'target\dist\Panicbox.asi'), $license, $pluginNotices, (Join-Path $root 'README.md'), $source)
    "Panicbox-CLI-$Version-windows-x64.zip" = @((Join-Path $root 'target\dist\panicbox.exe'), $license, $cliNotices, $source)
}
foreach ($zipName in $packages.Keys) {
    $zip = Join-Path $output $zipName
    Compress-Archive -LiteralPath $packages[$zipName] -DestinationPath $zip -Force
    $hash = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant()
    [IO.File]::WriteAllText("$zip.sha256", "$hash *$zipName`n")
}
