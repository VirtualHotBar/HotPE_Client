<#
.SYNOPSIS
Build the native Windows portable archive locally.

.EXAMPLE
powershell -File rust/package.ps1

.EXAMPLE
pwsh -File rust/package.ps1 -OutputDirectory C:/build/HotPE

.EXAMPLE
pwsh -File rust/package.ps1 -Renderer Software -OutputDirectory C:/build/HotPE-Software

.EXAMPLE
pwsh -File rust/package.ps1 -WebView2SdkPackage C:/downloads/Microsoft.Web.WebView2.nupkg

The default output is out/rust/HotPE_Client.7z. It contains a single
HotPE_Client directory with the client. The tools and the Docs WebView2
loader are embedded into the executable and extracted to a temporary
directory at runtime. The script builds on x64 Windows using Rust and the
bundled 7-Zip, and uses the SDK archive pinned in webview2-loader.json.
#>
[CmdletBinding()]
param(
    [string]$OutputDirectory,
    [ValidateSet('Skia', 'Software')]
    [string]$Renderer = 'Skia',
    [string]$WebView2SdkPackage
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

if ($env:OS -ne 'Windows_NT') {
    throw 'Run this packaging script on Windows with a native Rust toolchain.'
}

$Repository = Split-Path -Parent $PSScriptRoot
$Manifest = Join-Path $PSScriptRoot 'Cargo.toml'
$Program = 'HotPE_Client.exe'
$Application = 'HotPE_Client'
$SevenZip = Join-Path $Repository 'resources/tools/7z/7z.exe'
$RendererArgs = @()
if ($Renderer -eq 'Software') {
    $RendererArgs = @('--no-default-features', '--features', 'winit-software')
}

if ([string]::IsNullOrWhiteSpace($OutputDirectory)) {
    $OutputDirectory = Join-Path $Repository 'out/rust'
}
$OutputDirectory = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputDirectory)
$null = [IO.Directory]::CreateDirectory($OutputDirectory)
if ($WebView2SdkPackage) {
    $WebView2SdkPackage = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($WebView2SdkPackage)
}

function Copy-PackageFile {
    param([string]$From, [string]$To)

    $Source = Get-Item -LiteralPath $From
    if ($Source.PSIsContainer -or ($Source.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Expected a regular source file: $From"
    }
    $null = [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($To))
    Copy-Item -LiteralPath $From -Destination $To -Force
}

function Export-WebView2Files {
    param([string]$SdkManifest, [string]$SdkArchive, [string]$StageDirectory, [string]$Destination)

    $Sdk = Get-Content -LiteralPath $SdkManifest -Raw | ConvertFrom-Json
    if (-not $SdkArchive) {
        $SdkArchive = Join-Path $StageDirectory 'Microsoft.Web.WebView2.nupkg'
        Invoke-WebRequest -UseBasicParsing -TimeoutSec 90 -Uri $Sdk.sdk_url -OutFile $SdkArchive
    }
    if ((Get-FileHash -LiteralPath $SdkArchive -Algorithm SHA256).Hash -ine $Sdk.sdk_sha256) {
        throw 'The WebView2 SDK archive does not match the pinned SHA-256.'
    }

    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $DestinationRoot = [IO.Path]::GetFullPath($Destination)
    $Zip = [IO.Compression.ZipFile]::OpenRead($SdkArchive)
    try {
        foreach ($File in $Sdk.files) {
            $Entry = $Zip.GetEntry($File.source)
            if (-not $Entry) {
                throw "The WebView2 SDK is missing $($File.source)."
            }
            if (
                [IO.Path]::IsPathRooted($File.destination) -or
                @($File.destination -split '[\\/]') -contains '..'
            ) {
                throw "The WebView2 destination is not a safe relative path: $($File.destination)"
            }
            $OutputFile = [IO.Path]::GetFullPath((Join-Path $Destination $File.destination))
            if (-not $OutputFile.StartsWith($DestinationRoot + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase)) {
                throw "The WebView2 destination escapes the staging directory: $($File.destination)"
            }
            $null = [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($OutputFile))
            [IO.Compression.ZipFileExtensions]::ExtractToFile($Entry, $OutputFile)
            if ((Get-FileHash -LiteralPath $OutputFile -Algorithm SHA256).Hash -ine $File.sha256) {
                throw "The packaged WebView2 file does not match its pinned SHA-256: $($File.destination)"
            }
        }
    }
    finally {
        $Zip.Dispose()
    }
}

Push-Location -LiteralPath $Repository
$SdkStage = $null
$PreviousLoader = [Environment]::GetEnvironmentVariable('HOTPE_WEBVIEW2_LOADER')
try {
    $SdkStage = Join-Path $OutputDirectory ('.hotpe-webview2-' + [Guid]::NewGuid().ToString('N'))
    $null = [IO.Directory]::CreateDirectory($SdkStage)
    $SdkManifestPath = Join-Path $PSScriptRoot 'webview2-loader.json'
    Export-WebView2Files $SdkManifestPath $WebView2SdkPackage $SdkStage $SdkStage
    $SdkManifest = Get-Content -LiteralPath $SdkManifestPath -Raw | ConvertFrom-Json
    foreach ($File in $SdkManifest.files) {
        if (-not $File.PSObject.Properties['embed']) {
            throw "webview2-loader.json entry $($File.destination) has no embed flag."
        }
    }
    $Embedded = @($SdkManifest.files | Where-Object { $_.embed })
    if ($Embedded.Count -ne 1) {
        throw 'webview2-loader.json must declare exactly one embedded loader.'
    }
    $env:HOTPE_WEBVIEW2_LOADER = Join-Path $SdkStage $Embedded[0].destination

    $BuildOutput = & cargo build --locked --release --manifest-path $Manifest --message-format=json-render-diagnostics --bin $Application @RendererArgs
    $BuildExitCode = $LASTEXITCODE
    $Executables = @{}
    foreach ($Line in $BuildOutput) {
        $Entry = $Line | ConvertFrom-Json
        if ($Entry.reason -eq 'compiler-message' -and $Entry.message.rendered) {
            Write-Host $Entry.message.rendered -NoNewline
        }
        if (
            $Entry.reason -eq 'compiler-artifact' -and
            $Entry.target.name -ceq $Application -and
            $Entry.target.kind -contains 'bin' -and
            $Entry.executable
        ) {
            $Executables[$Entry.target.name] = $Entry.executable
        }
    }
    $Executable = $Executables[$Application]
    if (
        $BuildExitCode -ne 0 -or
        -not $Executable -or
        [IO.Path]::GetFileName($Executable) -cne $Program
    ) {
        throw "The Rust build did not produce $Program."
    }
    $Image = [IO.File]::ReadAllBytes($Executable)
    $PeOffset = [BitConverter]::ToInt32($Image, 0x3C)
    if (
        $PeOffset -le 0 -or
        $PeOffset + 6 -gt $Image.Length -or
        $Image[$PeOffset] -ne 0x50 -or
        $Image[$PeOffset + 1] -ne 0x45 -or
        $Image[$PeOffset + 2] -ne 0 -or
        $Image[$PeOffset + 3] -ne 0 -or
        [BitConverter]::ToUInt16($Image, $PeOffset + 4) -ne 0x8664
    ) {
        throw "The produced executable is not an AMD64 PE image: $Executable"
    }

    $Compiler = & rustc -vV
    if ($LASTEXITCODE -ne 0) {
        throw 'Cannot determine the Rust host triple.'
    }
    $TargetLine = $Compiler | Where-Object { $_ -like 'host: *' } | Select-Object -First 1
    if (-not $TargetLine) {
        throw 'Rust did not report a host triple.'
    }
    $Target = $TargetLine.Substring('host: '.Length)
    $ConfiguredTarget = [Environment]::GetEnvironmentVariable('CARGO_BUILD_TARGET')
    if ($ConfiguredTarget) {
        $Target = $ConfiguredTarget
    }
    if ($Target -notmatch '^x86_64-pc-windows-(msvc|gnu)$') {
        throw "This package requires x64 Windows binaries, but the Rust target is $Target."
    }
    $MetadataOutput = & cargo metadata --locked --manifest-path $Manifest --format-version 1 --filter-platform $Target @RendererArgs
    if ($LASTEXITCODE -ne 0) {
        throw 'Cannot locate dependency license files.'
    }
    $Metadata = ($MetadataOutput -join "`n") | ConvertFrom-Json

    $Stage = Join-Path $OutputDirectory ('.hotpe-package-' + [Guid]::NewGuid().ToString('N'))
    $Payload = Join-Path $Stage $Application
    $Archive = Join-Path $Stage "$Application.7z"
    $FinalArchive = Join-Path $OutputDirectory "$Application.7z"
    $PreviousArchive = Join-Path $Stage 'previous.7z'
    $KeepStage = $false
    try {
        $null = [IO.Directory]::CreateDirectory($Payload)
        Copy-PackageFile $Executable (Join-Path $Payload $Program)
        Copy-PackageFile (Join-Path $Repository 'LICENSE') (Join-Path $Payload 'LICENSE')
        Copy-PackageFile (Join-Path $PSScriptRoot 'ui/SEMI-ICONS-LICENSE.txt') (Join-Path $Payload 'licenses/Semi-Icons.txt')
        Copy-PackageFile (Join-Path $PSScriptRoot 'ui/ICON-PARK-LICENSE.txt') (Join-Path $Payload 'licenses/IconPark.txt')
        Copy-PackageFile (Join-Path $PSScriptRoot 'ui/fonts/Noto-Emoji-OFL.txt') (Join-Path $Payload 'licenses/Noto-Emoji-OFL.txt')
        $Sdk = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'webview2-loader.json') -Raw | ConvertFrom-Json
        foreach ($File in $Sdk.files) {
            if (-not $File.embed) {
                Copy-PackageFile (Join-Path $SdkStage $File.destination) (Join-Path $Payload $File.destination)
            }
        }

        foreach ($Package in $Metadata.packages) {
            $PackageDirectory = Split-Path -Parent $Package.manifest_path
            if ($PackageDirectory -ieq $PSScriptRoot) {
                continue
            }
            $LicenseDirectory = Join-Path $Payload ("licenses/rust/{0}-{1}" -f $Package.name, $Package.version)
            $Notices = @(Get-ChildItem -LiteralPath $PackageDirectory -Recurse -File | Where-Object {
                $Relative = [IO.Path]::GetRelativePath($PackageDirectory, $_.FullName)
                $ParentParts = @($Relative -split '[\\/]' | Select-Object -SkipLast 1)
                $_.Name -like 'LICENSE*' -or $_.Name -like 'COPYING*' -or $_.Name -like 'NOTICE*' -or
                @($ParentParts | Where-Object { $_ -ieq 'LICENSES' }).Count -ne 0
            })
            $Copied = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
            foreach ($Notice in $Notices) {
                $Relative = [IO.Path]::GetRelativePath($PackageDirectory, $Notice.FullName)
                if ($Copied.Add($Relative)) {
                    Copy-PackageFile $Notice.FullName (Join-Path $LicenseDirectory $Relative)
                }
            }
            if ($Package.license_file) {
                $Declared = Join-Path $PackageDirectory $Package.license_file
                if (Test-Path -LiteralPath $Declared -PathType Leaf) {
                    $Relative = [IO.Path]::GetRelativePath($PackageDirectory, $Declared)
                    if ($Copied.Add($Relative)) {
                        Copy-PackageFile $Declared (Join-Path $LicenseDirectory $Relative)
                    }
                }
            }
        }

        $Readme = @'
# HotPE Client

Extract the complete HotPE_Client folder and run HotPE_Client.exe.
The native interface is built with Rust and Slint.
The Docs page embeds the installed WebView2 Runtime and opens the official
site in the default browser when WebView2 is unavailable.
The bundled tools and the WebView2 loader are embedded in the executable.
They are extracted to a temporary directory at startup and removed on exit.

## Portable data

The application reads and saves resources/config.json in this folder.
The resources/files directory holds downloads. Keep both when copying
the client or moving an existing configuration and download cache.
System boot and USB maintenance may require administrator permissions.

For project information and usage guides see https://www.hotpe.top/.
License notices for bundled interface assets and Rust dependencies
are under licenses/.
'@
        [IO.File]::WriteAllText((Join-Path $Payload 'README.md'), $Readme)

        Push-Location -LiteralPath $Stage
        try {
            & $SevenZip a -t7z -mx=9 -- $Archive $Application
            if ($LASTEXITCODE -ne 0) {
                throw '7-Zip failed to create the archive.'
            }
            & $SevenZip t -- $Archive
            if ($LASTEXITCODE -ne 0) {
                throw '7-Zip failed to verify the archive.'
            }
            $Listing = & $SevenZip l -slt -ba -- $Archive
            if ($LASTEXITCODE -ne 0) {
                throw '7-Zip failed to list the archive.'
            }
            $Paths = @($Listing | Where-Object { $_ -like 'Path = *' } | ForEach-Object {
                $_.Substring('Path = '.Length).Replace('\', '/')
            })
            $Unexpected = @($Paths | Where-Object {
                ($_ -cne $Application -and -not $_.StartsWith("$Application/")) -or
                $_ -ceq "$Application/resources" -or
                $_.StartsWith("$Application/resources/") -or
                $_ -ceq "$Application/WebView2Loader.dll"
            })
            if (
                $Paths -cnotcontains "$Application/$Program" -or
                $Paths -cnotcontains "$Application/licenses/Semi-Icons.txt" -or
                $Unexpected.Count -ne 0
            ) {
                throw "The archive does not match the expected portable layout: $($Unexpected -join ', ')"
            }
        }
        finally {
            Pop-Location
        }

        if ([IO.File]::Exists($FinalArchive)) {
            $ExistingArchive = Get-Item -LiteralPath $FinalArchive
            if ($ExistingArchive.Attributes -band [IO.FileAttributes]::ReparsePoint) {
                throw "The existing archive is a link: $FinalArchive"
            }
            try {
                [IO.File]::Replace($Archive, $FinalArchive, $PreviousArchive)
            }
            catch {
                if ([IO.File]::Exists($PreviousArchive) -and -not [IO.File]::Exists($FinalArchive)) {
                    try {
                        [IO.File]::Move($PreviousArchive, $FinalArchive)
                    }
                    catch {
                        $KeepStage = $true
                        throw "Cannot restore the previous archive from $PreviousArchive"
                    }
                }
                throw
            }
        }
        else {
            [IO.File]::Move($Archive, $FinalArchive)
        }
        $Hash = (Get-FileHash -LiteralPath $FinalArchive -Algorithm SHA256).Hash.ToLowerInvariant()
        Write-Output "$Hash  $FinalArchive"
    }
    finally {
        if (-not $KeepStage -and (Test-Path -LiteralPath $Stage -PathType Container)) {
            Remove-Item -LiteralPath $Stage -Recurse -Force
        }
    }
}
finally {
    try {
        if ($null -eq $PreviousLoader) {
            Remove-Item Env:HOTPE_WEBVIEW2_LOADER -ErrorAction SilentlyContinue
        }
        else {
            $env:HOTPE_WEBVIEW2_LOADER = $PreviousLoader
        }
        if ($SdkStage -and (Test-Path -LiteralPath $SdkStage -PathType Container)) {
            Remove-Item -LiteralPath $SdkStage -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
    finally {
        Pop-Location
    }
}
