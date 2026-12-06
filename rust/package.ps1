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
HotPE_Client directory with the client, Docs helper, and bundled tools.
The script builds on x64 Windows using Rust and the bundled 7-Zip. It uses
the SDK archive pinned in webview2-loader.json for the optional Docs loader.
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
$DocsProgram = 'HotPE_Docs.exe'
$DocsApplication = 'HotPE_Docs'
$DocsTools = 'resources/tools/docs'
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
    $Zip = [IO.Compression.ZipFile]::OpenRead($SdkArchive)
    try {
        foreach ($File in $Sdk.files) {
            $Entry = $Zip.GetEntry($File.source)
            if (-not $Entry) {
                throw "The WebView2 SDK is missing $($File.source)."
            }
            $OutputFile = Join-Path $Destination $File.destination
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
try {
    $BuildOutput = & cargo build --locked --release --manifest-path $Manifest --message-format=json-render-diagnostics --bin $Application --bin $DocsApplication @RendererArgs
    $BuildExitCode = $LASTEXITCODE
    $Executables = @{}
    foreach ($Line in $BuildOutput) {
        $Entry = $Line | ConvertFrom-Json
        if ($Entry.reason -eq 'compiler-message' -and $Entry.message.rendered) {
            Write-Host $Entry.message.rendered -NoNewline
        }
        if (
            $Entry.reason -eq 'compiler-artifact' -and
            @($Application, $DocsApplication) -ccontains $Entry.target.name -and
            $Entry.target.kind -contains 'bin' -and
            $Entry.executable
        ) {
            $Executables[$Entry.target.name] = $Entry.executable
        }
    }
    $Executable = $Executables[$Application]
    $DocsExecutable = $Executables[$DocsApplication]
    if (
        $BuildExitCode -ne 0 -or
        -not $Executable -or -not $DocsExecutable -or
        [IO.Path]::GetFileName($Executable) -cne $Program -or
        [IO.Path]::GetFileName($DocsExecutable) -cne $DocsProgram
    ) {
        throw "The Rust build did not produce $Program and $DocsProgram."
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

    $Tools = & git -c core.quotePath=false ls-files -- 'resources/tools'
    if ($LASTEXITCODE -ne 0 -or @($Tools).Count -eq 0) {
        throw 'Cannot list bundled tools. Run from a checkout of the repository.'
    }

    $Stage = Join-Path $OutputDirectory ('.hotpe-package-' + [Guid]::NewGuid().ToString('N'))
    $Payload = Join-Path $Stage $Application
    $Archive = Join-Path $Stage "$Application.7z"
    $FinalArchive = Join-Path $OutputDirectory "$Application.7z"
    $PreviousArchive = Join-Path $Stage 'previous.7z'
    $KeepStage = $false
    try {
        $null = [IO.Directory]::CreateDirectory($Payload)
        Copy-PackageFile $Executable (Join-Path $Payload $Program)
        Copy-PackageFile $DocsExecutable (Join-Path $Payload "$DocsTools/$DocsProgram")
        Copy-PackageFile (Join-Path $Repository 'LICENSE') (Join-Path $Payload 'LICENSE')
        Copy-PackageFile (Join-Path $PSScriptRoot 'ui/SEMI-ICONS-LICENSE.txt') (Join-Path $Payload 'licenses/Semi-Icons.txt')
        Copy-PackageFile (Join-Path $PSScriptRoot 'ui/ICON-PARK-LICENSE.txt') (Join-Path $Payload 'licenses/IconPark.txt')
        Copy-PackageFile (Join-Path $PSScriptRoot 'help/LICENSE-MIT') (Join-Path $Payload 'licenses/HotPE-Docs-MIT.txt')
        Copy-PackageFile (Join-Path $PSScriptRoot 'help/LICENSE-MINISEARCH') (Join-Path $Payload 'licenses/MiniSearch-MIT.txt')
        Copy-PackageFile (Join-Path $PSScriptRoot 'ui/fonts/Noto-Emoji-OFL.txt') (Join-Path $Payload 'licenses/Noto-Emoji-OFL.txt')
        foreach ($Tool in $Tools) {
            Copy-PackageFile (Join-Path $Repository $Tool) (Join-Path $Payload $Tool)
        }
        Export-WebView2Files (Join-Path $PSScriptRoot 'webview2-loader.json') $WebView2SdkPackage $Stage $Payload

        foreach ($Package in $Metadata.packages) {
            $PackageDirectory = Split-Path -Parent $Package.manifest_path
            if ($PackageDirectory -ieq $PSScriptRoot) {
                continue
            }
            $LicenseDirectory = Join-Path $Payload ("licenses/rust/{0}-{1}" -f $Package.name, $Package.version)
            $Notices = @(Get-ChildItem -LiteralPath $PackageDirectory -File | Where-Object {
                $_.Name -like 'LICENSE*' -or $_.Name -like 'COPYING*' -or $_.Name -like 'NOTICE*'
            })
            if ($Package.license_file) {
                $Declared = Join-Path $PackageDirectory $Package.license_file
                if (Test-Path -LiteralPath $Declared -PathType Leaf) {
                    $Notices += Get-Item -LiteralPath $Declared
                }
            }
            foreach ($Notice in $Notices) {
                Copy-PackageFile $Notice.FullName (Join-Path $LicenseDirectory $Notice.Name)
            }
            $LicenseSet = Join-Path $PackageDirectory 'LICENSES'
            if (Test-Path -LiteralPath $LicenseSet -PathType Container) {
                foreach ($Notice in Get-ChildItem -LiteralPath $LicenseSet -File) {
                    Copy-PackageFile $Notice.FullName (Join-Path (Join-Path $LicenseDirectory 'LICENSES') $Notice.Name)
                }
            }
        }

        $Readme = @'
# HotPE Client

Extract the complete HotPE_Client folder and run HotPE_Client.exe.
The native interface is built with Rust and Slint.
Docs uses the installed WebView2 Runtime when available and opens in the
default browser otherwise.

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
            if (
                $Paths -cnotcontains "$Application/$Program" -or
                $Paths -cnotcontains "$Application/resources/tools/7z/7z.exe" -or
                $Paths -cnotcontains "$Application/$DocsTools/$DocsProgram" -or
                $Paths -cnotcontains "$Application/$DocsTools/WebView2Loader.dll" -or
                $Paths -cnotcontains "$Application/licenses/MiniSearch-MIT.txt" -or
                @($Paths | Where-Object { $_ -cne $Application -and -not $_.StartsWith("$Application/") }).Count -ne 0
            ) {
                throw 'The archive does not match the legacy portable layout.'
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
    Pop-Location
}
