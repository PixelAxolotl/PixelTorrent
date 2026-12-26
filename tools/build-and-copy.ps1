param(
    # Smallest exe (fat LTO, one codegen unit). Much slower to compile; use for shipping.
    [switch]$Dist,
    # Parallel rustc jobs. 1 avoids exhausting the paging file on small machines;
    # raise it (e.g. -Jobs 4) if you have RAM to spare for a much faster build.
    [int]$Jobs = 1
)
$ErrorActionPreference = "Stop"

$repoRoot = Split-Path -Parent $PSScriptRoot
$manifest = Join-Path $repoRoot "app\Cargo.toml"
$profileDir = if ($Dist) { "dist" } else { "release" }
$profileName = $profileDir
$builtExe = Join-Path $repoRoot "app\target\$profileDir\pixeltorrent.exe"
$rootExe = Join-Path $repoRoot "PixelTorrent.exe"
# Named, because cargo only finds it by itself when run from inside the repository.
$cargoConfig = Join-Path $repoRoot ".cargo\config.toml"

$cargo = Join-Path $env:USERPROFILE ".cargo\bin\cargo.exe"
if (-not (Test-Path $cargo)) {
    $cargoCommand = Get-Command cargo -ErrorAction SilentlyContinue
    if (-not $cargoCommand) {
        throw "cargo was not found at $cargo and is not on PATH"
    }
    $cargo = $cargoCommand.Source
}
if (-not (Test-Path $manifest)) {
    throw "Cargo manifest was not found at $manifest"
}

# The app may still be running when the fresh executable is ready. Windows can
# also keep the image handle for a beat after the process exits (OneDrive or an
# antivirus scanning the new file), so matching the running process by path and
# retrying the copy is the difference between a transient failure and a broken
# build. Retry for ~10 s, then fail loudly rather than leave a stale artifact.
function Test-SamePath {
    param([string]$Left, [string]$Right)
    if (-not $Left -or -not $Right) { return $false }
    $leftPath = $Left -replace '^\\\\\?\\', ''
    $rightPath = $Right -replace '^\\\\\?\\', ''
    return [String]::Equals($leftPath, $rightPath, [StringComparison]::OrdinalIgnoreCase)
}

function Stop-PixelTorrentForPath {
    param([Parameter(Mandatory = $true)][string]$Path)
    $stopped = 0
    $ids = @()
    try {
        $ids = @(Get-CimInstance Win32_Process -Filter "Name = 'PixelTorrent.exe' OR Name = 'pixeltorrent.exe'" -ErrorAction Stop |
            Where-Object { Test-SamePath -Left $_.ExecutablePath -Right $Path } |
            Select-Object -ExpandProperty ProcessId)
    }
    catch {
        $ids = @()
    }
    if ($ids.Count -eq 0) {
        # Fall back to process objects when CIM cannot report a path.
        $ids = @(Get-Process -Name "PixelTorrent", "pixeltorrent" -ErrorAction SilentlyContinue |
            Where-Object { Test-SamePath -Left $_.Path -Right $Path } |
            Select-Object -ExpandProperty Id)
    }
    foreach ($processId in $ids) {
        Write-Output "Stopping running PixelTorrent.exe (PID $processId) to replace the executable"
        try {
            Stop-Process -Id $processId -Force -ErrorAction Stop
            $stopped++
        }
        catch {
            Write-Output "Warning: could not stop PixelTorrent.exe (PID $processId): $($_.Exception.Message)"
        }
    }
    return $stopped
}

function Copy-WithRetry {
    param(
        [Parameter(Mandatory = $true)][string]$Source,
        [Parameter(Mandatory = $true)][string]$Destination,
        [string]$ProcessPath = "",
        [int]$Attempts = 40,
        [int]$DelayMs = 250
    )
    $lastError = $null
    for ($attempt = 1; $attempt -le $Attempts; $attempt++) {
        try {
            Copy-Item -LiteralPath $Source -Destination $Destination -Force -ErrorAction Stop
            return
        }
        catch {
            $lastError = $_
            if ($ProcessPath) {
                [void](Stop-PixelTorrentForPath -Path $ProcessPath)
            }
            if ($attempt -lt $Attempts) {
                Start-Sleep -Milliseconds $DelayMs
            }
        }
    }
    throw "Could not replace $Destination after $Attempts attempts: $($lastError.Exception.Message)"
}

# Single job avoids exhausting the Windows paging file on smaller machines.
# Use the lld linker shipped with Rust; it links this binary faster than MSVC link.exe.
& $cargo build --profile $profileName --manifest-path $manifest -j $Jobs --config $cargoConfig --config "target.x86_64-pc-windows-msvc.linker='rust-lld'"
if ($LASTEXITCODE -ne 0) {
    throw "Build failed with exit code $LASTEXITCODE"
}

if (-not (Test-Path $builtExe)) {
    throw "Build completed but the executable was not found at $builtExe"
}

# Close an already-running copy first so the common case does not spend a retry
# on a predictable failure, then copy with the retry loop.
[void](Stop-PixelTorrentForPath -Path $rootExe)
Copy-WithRetry -Source $builtExe -Destination $rootExe -ProcessPath $rootExe

Write-Output "Copied $builtExe to $rootExe"

# Crash reports give a module offset; the matching PDB is what turns it into a
# function and line. Keep it beside the exe when the Rust build emits one.
$builtPdb = Join-Path (Split-Path -Parent $builtExe) "pixeltorrent.pdb"
$rootPdb = [System.IO.Path]::ChangeExtension($rootExe, ".pdb")
if (Test-Path $builtPdb) {
    try {
        Copy-WithRetry -Source $builtPdb -Destination $rootPdb -ProcessPath $rootExe -Attempts 8
        Write-Output "Copied $builtPdb to $rootPdb"
    }
    catch {
        Write-Output "Warning: could not copy $builtPdb ($($_.Exception.Message))"
    }
}
