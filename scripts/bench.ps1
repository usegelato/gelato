<#
Times Gelato against Scoop on one machine: listing, searching, showing info, installing and
uninstalling a fixed set of apps. Downloads are cached before anything is timed (and restored
before every install), so the network isn't part of the numbers. Each tool gets its own root
folder and cache. Writes hyperfine's JSON for every command, and a summary, bench.json, to -Out.

Runs in .github/workflows/bench.yml. It installs Scoop and Gelato, adds them to the user's PATH and
writes Scoop's config file, so don't run it on your own machine.
#>
[CmdletBinding()]
param(
    [string] $Out = 'bench-results',
    [string[]] $Apps = @('7zip', 'git', 'ripgrep', 'fd', 'nodejs-lts', 'python'),
    # Timed runs for the quick commands, and for install and uninstall.
    [int] $Runs = 10,
    [int] $SlowRuns = 5,
    # Internal: hyperfine's --prepare calls the script back with these to reset a tool's root.
    [ValidateSet('', 'clean', 'installed')] [string] $Prepare = '',
    [ValidateSet('', 'scoop', 'gelato')] [string] $Tool = ''
)
$ErrorActionPreference = 'Stop'
# `pwsh -File` passes "a,b,c" as one string.
$Apps = @($Apps | ForEach-Object { $_ -split ',' } | Where-Object { $_ })
$temp = if ($env:RUNNER_TEMP) { $env:RUNNER_TEMP } else { [IO.Path]::GetTempPath() }
$work = Join-Path $temp 'gelato-bench'
$tools = 'scoop', 'gelato'

function Get-Root([string] $Name) { Join-Path $work $Name }

function Get-ToolExe([string] $Name) {
    $shim = if ($Name -eq 'scoop') { 'scoop.cmd' } else { 'gelato.exe' }
    Join-Path (Get-Root $Name) "shims\$shim"
}

function ConvertTo-Slash([string] $Path) { $Path.Replace('\', '/') }

# What hyperfine times. Gelato: its shim, as users run it. Scoop: what its scoop.cmd shim starts on
# a machine without PowerShell 7, Windows PowerShell running scoop.ps1 (minus cmd.exe's own start).
function Get-BenchCommand([string] $Name) {
    if ($Name -eq 'scoop') {
        $script = ConvertTo-Slash (Join-Path (Get-Root scoop) 'apps\scoop\current\bin\scoop.ps1')
        "powershell.exe -NoProfile -ExecutionPolicy Bypass -File $script"
    } else {
        ConvertTo-Slash (Get-ToolExe gelato)
    }
}

# Points SCOOP and SCOOP_CACHE (both tools read them) at the tool's own folders.
function Use-Tool([string] $Name) {
    $env:SCOOP = Get-Root $Name
    $env:SCOOP_CACHE = Join-Path (Get-Root $Name) 'cache'
}

function Invoke-Tool([string] $Name, [string[]] $Arguments) {
    & (Get-ToolExe $Name) @Arguments
    if ($LASTEXITCODE -ne 0) { throw "$Name $Arguments failed ($LASTEXITCODE)" }
}

function Get-InstalledApp([string] $Name) {
    $apps = Join-Path (Get-Root $Name) 'apps'
    if (-not (Test-Path $apps)) { return @() }
    @(Get-ChildItem $apps -Directory | Where-Object Name -NotIn 'scoop', 'gelato' | ForEach-Object Name)
}

function Copy-Folder([string] $From, [string] $To) {
    robocopy $From $To /E /NFL /NDL /NJH /NJS /NP | Out-Null
    if ($LASTEXITCODE -ge 8) { throw "robocopy $From $To failed ($LASTEXITCODE)" }
    $global:LASTEXITCODE = 0
}

# Gelato's uninstall also deletes the app's downloads, so every install starts from the saved cache.
function Reset-Tool([string] $Name, [string] $State) {
    Use-Tool $Name
    $installed = Get-InstalledApp $Name
    if ($State -eq 'clean' -and $installed) {
        & (Get-ToolExe $Name) uninstall @installed *> $null
    }
    Copy-Folder (Join-Path $work "$Name-cache") $env:SCOOP_CACHE
    if ($State -eq 'installed') {
        $missing = @($Apps | Where-Object { $_ -notin $installed })
        if ($missing) { Invoke-Tool $Name (@('install') + $missing) *> $null }
    }
}

if ($Prepare) {
    Reset-Tool $Tool $Prepare
    exit 0
}

New-Item -ItemType Directory -Force $work, $Out | Out-Null
$Out = (Resolve-Path $Out).Path
hyperfine --version

Write-Host '::group::Install Scoop'
Use-Tool scoop
$installer = Join-Path $work 'install-scoop.ps1'
Invoke-RestMethod https://get.scoop.sh -OutFile $installer
& $installer -ScoopDir (Get-Root scoop) -RunAsAdmin
Write-Host '::endgroup::'

Write-Host '::group::Install Gelato'
Use-Tool gelato
& ([scriptblock]::Create((Invoke-RestMethod https://raw.githubusercontent.com/usegelato/gelato/main/install.ps1)))
Write-Host '::endgroup::'

# Both keep `last_update` in Scoop's config; a fresh one stops either refreshing mid-benchmark.
$versions = [ordered]@{}
foreach ($name in $tools) {
    Write-Host "::group::Update $name and its buckets"
    Use-Tool $name
    & (Get-ToolExe $name) update
    $text = (& (Get-ToolExe $name) --version | Out-String)
    $versions[$name] = if ($text -match 'v?(\d+\.\d+\.\d+)') { $Matches[1] } else { $text.Trim() }
    Write-Host '::endgroup::'
}

foreach ($name in $tools) {
    Write-Host "::group::Download the apps with $name"
    Use-Tool $name
    Invoke-Tool $name (@('install') + $Apps)
    Copy-Folder $env:SCOOP_CACHE (Join-Path $work "$name-cache")
    Write-Host '::endgroup::'
}

$appList = $Apps -join ' '
$benchmarks = @(
    @{ name = 'list'; args = 'list'; runs = $Runs }
    @{ name = 'search'; args = 'search ripgrep'; runs = $Runs }
    @{ name = 'info'; args = 'info git'; runs = $Runs }
    @{ name = 'install'; args = "install $appList"; runs = $SlowRuns; prepare = 'clean' }
    @{ name = 'uninstall'; args = "uninstall $appList"; runs = $SlowRuns; prepare = 'installed' }
)

foreach ($bench in $benchmarks) {
    foreach ($name in $tools) {
        Write-Host "::group::$name $($bench.args)"
        Use-Tool $name
        # No shell (-N): hyperfine splits commands like a POSIX shell, so paths use forward slashes.
        $hyperfine = @(
            '-N',
            '--runs', $bench.runs,
            '--export-json', (Join-Path $Out "$($bench.name)-$name.json"),
            '--command-name', "$name $($bench.args)"
        )
        if ($bench.prepare) {
            $hyperfine += '--prepare', ("pwsh -NoProfile -File $(ConvertTo-Slash $PSCommandPath) " +
                "-Prepare $($bench.prepare) -Tool $name -Apps $($Apps -join ',')")
        } else {
            $hyperfine += '--warmup', '1'
        }
        hyperfine @hyperfine "$(Get-BenchCommand $name) $($bench.args)"
        if ($LASTEXITCODE -ne 0) { throw "hyperfine failed for $name $($bench.args)" }
        Write-Host '::endgroup::'
    }
}

$results = foreach ($bench in $benchmarks) {
    $row = [ordered]@{ name = $bench.name; command = $bench.args }
    foreach ($name in $tools) {
        $r = (Get-Content (Join-Path $Out "$($bench.name)-$name.json") -Raw | ConvertFrom-Json).results[0]
        $row[$name] = [ordered]@{
            median = $r.median; mean = $r.mean; stddev = $r.stddev
            min = $r.min; max = $r.max; runs = $r.times.Count
        }
    }
    [pscustomobject]$row
}

$cpu = Get-CimInstance Win32_Processor | Select-Object -First 1
$computer = Get-CimInstance Win32_ComputerSystem
$runUrl = $null
if ($env:GITHUB_RUN_ID) {
    $runUrl = "$env:GITHUB_SERVER_URL/$env:GITHUB_REPOSITORY/actions/runs/$env:GITHUB_RUN_ID"
}
$summary = [ordered]@{
    date = (Get-Date).ToUniversalTime().ToString('yyyy-MM-dd')
    run = $runUrl
    machine = [ordered]@{
        runner = 'GitHub Actions windows-latest'
        image = "$env:ImageOS $env:ImageVersion".Trim()
        cpu = $cpu.Name.Trim()
        threads = $computer.NumberOfLogicalProcessors
        memoryGb = [math]::Round($computer.TotalPhysicalMemory / 1GB)
    }
    versions = $versions
    apps = $Apps
    results = @($results)
}
$summary | ConvertTo-Json -Depth 6 | Set-Content -Encoding utf8 (Join-Path $Out 'bench.json')

if ($env:GITHUB_STEP_SUMMARY) {
    $md = @(
        "## Gelato $($versions.gelato) vs Scoop $($versions.scoop)", '',
        "$($summary.machine.cpu), $($summary.machine.threads) threads. Median of the timed runs; downloads cached.", '',
        '| Command | Scoop | Gelato | Faster by |', '| --- | ---: | ---: | ---: |'
    )
    foreach ($r in $results) {
        $md += '| `{0}` | {1:N3} s | {2:N3} s | {3:N1}x |' -f
            $r.command, $r.scoop.median, $r.gelato.median, ($r.scoop.median / $r.gelato.median)
    }
    $md | Add-Content -Encoding utf8 $env:GITHUB_STEP_SUMMARY
}
