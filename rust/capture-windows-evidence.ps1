[CmdletBinding()]
param(
    [string]$CandidateDirectory = (Get-Location).Path,
    [uint32]$DiskNumber,
    [switch]$IncludeBcd
)

$ErrorActionPreference = 'Stop'
if ($env:OS -ne 'Windows_NT') {
    throw 'Run this evidence collector on Windows.'
}

$root = Get-Item -LiteralPath $CandidateDirectory
if (-not $root.PSIsContainer) {
    throw 'CandidateDirectory must be an unpacked HotPE Client directory.'
}

$hasDiskNumber = $PSBoundParameters.ContainsKey('DiskNumber')

function Read-Observation {
    param([scriptblock]$Read)

    try {
        [ordered]@{ status = 'ok'; data = @(& $Read) }
    } catch {
        [ordered]@{ status = 'unavailable'; error = $_.Exception.Message }
    }
}

# The tools and WebView2 loader are embedded in the executable and only exist below %TEMP%
# while the client runs, so the portable directory has no stable loader path to hash.
$files = @(
    'HotPE_Client.exe'
)
$candidate = foreach ($relativePath in $files) {
    $path = Join-Path $root.FullName $relativePath
    if (Test-Path -LiteralPath $path -PathType Leaf) {
        $hash = Read-Observation { (Get-FileHash -Algorithm SHA256 -LiteralPath $path).Hash.ToLowerInvariant() }
        [ordered]@{ path = $relativePath; present = $true; sha256 = $hash }
    } else {
        [ordered]@{ path = $relativePath; present = $false }
    }
}

$operatingSystem = Read-Observation {
    Get-ComputerInfo -Property OsName, OsVersion, OsArchitecture, BiosFirmwareType |
        Select-Object OsName, OsVersion, OsArchitecture, BiosFirmwareType
}
$disks = Read-Observation {
    Get-Disk |
        Where-Object { -not $hasDiskNumber -or $_.Number -eq $DiskNumber } |
        Select-Object Number, BusType, IsBoot, IsSystem, IsOffline, IsReadOnly, PartitionStyle, Size
}
$partitions = Read-Observation {
    Get-Partition |
        Where-Object { -not $hasDiskNumber -or $_.DiskNumber -eq $DiskNumber } |
        Select-Object DiskNumber, PartitionNumber, DriveLetter, Type, IsActive,
            @{ Name = 'MbrTypeHex'; Expression = {
                if ($null -ne $_.MbrType) { '0x{0:X2}' -f [byte]$_.MbrType }
            } },
            GptType, Offset, Size
}
$volumes = Read-Observation {
    Get-Volume | Select-Object DriveLetter, FileSystem, Size
}

$bcd = [ordered]@{ status = 'skipped' }
if ($IncludeBcd) {
    $bcd = Read-Observation {
        $executable = Join-Path ([Environment]::SystemDirectory) 'bcdedit.exe'
        $output = & $executable /enum all /v 2>&1
        if ($LASTEXITCODE -ne 0) {
            throw "BCDEdit /enum returned exit code $LASTEXITCODE."
        }
        $output | ForEach-Object { [string]$_ }
    }
}

[ordered]@{
    capturedAtUtc = [DateTime]::UtcNow.ToString('o')
    powershell = $PSVersionTable.PSVersion.ToString()
    uiCulture = (Get-UICulture).Name
    candidate = @($candidate)
    operatingSystem = $operatingSystem
    diskFilter = if ($hasDiskNumber) { $DiskNumber } else { $null }
    disks = $disks
    partitions = $partitions
    volumes = $volumes
    bcd = $bcd
} | ConvertTo-Json -Depth 6
