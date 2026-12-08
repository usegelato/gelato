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
    [ValidateSet('', 'scoop', 'gelato')] [string] $Tool = '',
    # Only rebuild bench.json from the hyperfine files in -Out (safe to run anywhere).
    [switch] $Summarize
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

# Apps with a `current` link: a folder left behind by a failed uninstall doesn't count.
function Get-InstalledApp([string] $Name) {
    $apps = Join-Path (Get-Root $Name) 'apps'
    if (-not (Test-Path $apps)) { return @() }
    @(Get-ChildItem $apps -Directory |
            Where-Object { $_.Name -notin 'scoop', 'gelato' -and (Test-Path (Join-Path $_.FullName 'current')) } |
            ForEach-Object Name)
}

# Throws unless every benchmarked app is installed ('installed') or none is ('clean').
function Assert-State([string] $Name, [string] $State) {
    $now = Get-InstalledApp $Name
    $wrong = if ($State -eq 'clean') {
        @($Apps | Where-Object { $_ -in $now })
    } else {
        @($Apps | Where-Object { $_ -notin $now })
    }
    if ($wrong) { throw "$Name should be $State, but isn't for: $($wrong -join ', ')" }
}

# Runs native commands without this pwsh's PSModulePath. pwsh fixes it up when it starts
# powershell.exe itself, but not for children of hyperfine: Windows PowerShell then can't load its
# own modules (Scoop fails on Get-FileHash and "installs" nothing). Unset, each PowerShell builds
# its default, as when started from Explorer or cmd. Only native commands run inside the block.
function Invoke-WithoutPwshModules([scriptblock] $Block) {
    $saved = [Environment]::GetEnvironmentVariable('PSModulePath')
    [Environment]::SetEnvironmentVariable('PSModulePath', $null)
    try { & $Block } finally { [Environment]::SetEnvironmentVariable('PSModulePath', $saved) }
}

# hyperfine hides what --prepare prints, so the resets log here; the workflow uploads it.
$prepareLog = Join-Path $work 'prepare.log'

function Copy-Folder([string] $From, [string] $To) {
    robocopy $From $To /E /NFL /NDL /NJH /NJS /NP | Out-Null
    if ($LASTEXITCODE -ge 8) { throw "robocopy $From $To failed ($LASTEXITCODE)" }
    $global:LASTEXITCODE = 0
}

# Gelato's uninstall also deletes the app's downloads, so every install starts from the saved cache.
function Reset-Tool([string] $Name, [string] $State) {
    Use-Tool $Name
    $installed = Get-InstalledApp $Name
    "--- $Name -> $State (installed: $($installed -join ' '))" | Add-Content $prepareLog
    if ($State -eq 'clean' -and $installed) {
        & (Get-ToolExe $Name) uninstall @installed *>> $prepareLog
        "exit $LASTEXITCODE" | Add-Content $prepareLog
    }
    Copy-Folder (Join-Path $work "$Name-cache") $env:SCOOP_CACHE
    if ($State -eq 'installed') {
        $missing = @($Apps | Where-Object { $_ -notin $installed })
        if ($missing) {
            & (Get-ToolExe $Name) install @missing *>> $prepareLog
            "exit $LASTEXITCODE" | Add-Content $prepareLog
        }
    }
    Assert-State $Name $State
}

$appList = $Apps -join ' '
$benchmarks = @(
    @{ name = 'list'; args = 'list'; runs = $Runs }
    @{ name = 'search'; args = 'search ripgrep'; runs = $Runs }
    @{ name = 'info'; args = 'info git'; runs = $Runs }
    @{ name = 'install'; args = "install $appList"; runs = $SlowRuns; prepare = 'clean' }
    @{ name = 'uninstall'; args = "uninstall $appList"; runs = $SlowRuns; prepare = 'installed' }
)

# Wall-clock statistics from one hyperfine JSON file: schema 2 (hyperfine 2) keeps them under
# summary.time_wall_clock, older versions at the top of each result.
function Get-Stat([string] $File) {
    $r = (Get-Content $File -Raw | ConvertFrom-Json).results[0]
    if ($r.summary) {
        $s = $r.summary.time_wall_clock
        $runs = $s.count
    } else {
        $s = $r
        $runs = $r.times.Count
    }
    if (-not $s.median) { throw "no wall-clock times in $File" }
    [ordered]@{
        median = $s.median; mean = $s.mean; stddev = $s.stddev
        min = $s.min; max = $s.max; runs = $runs
    }
}

# Writes bench.json, the run's details ($Meta) and every command's times, and the job summary.
function Write-Summary($Meta) {
    $results = foreach ($bench in $benchmarks) {
        $row = [ordered]@{ name = $bench.name; command = $bench.args }
        foreach ($name in $tools) {
            $row[$name] = Get-Stat (Join-Path $Out "$($bench.name)-$name.json")
        }
        [pscustomobject]$row
    }
    $Meta.results = @($results)
    $startup = Join-Path $Out 'startup.json'
    if (Test-Path $startup) { $Meta.powershellStartup = Get-Stat $startup }
    # UTF-8 without a BOM in Windows PowerShell too, so the website can import it as is.
    $json = ($Meta | ConvertTo-Json -Depth 6) + "`n"
    [IO.File]::WriteAllText((Join-Path $Out 'bench.json'), $json, [Text.UTF8Encoding]::new($false))

    if ($env:GITHUB_STEP_SUMMARY) {
        $md = @(
            "## Gelato $($Meta.versions.gelato) vs Scoop $($Meta.versions.scoop)", '',
            "$($Meta.machine.cpu), $($Meta.machine.threads) threads. Median of the timed runs; downloads cached.", '',
            '| Command | Scoop | Gelato | Scoop / Gelato |', '| --- | ---: | ---: | ---: |'
        )
        foreach ($r in $results) {
            $md += '| `{0}` | {1:N3} s | {2:N3} s | {3:N1}x |' -f
                $r.command, $r.scoop.median, $r.gelato.median, ($r.scoop.median / $r.gelato.median)
        }
        $md | Add-Content -Encoding utf8 $env:GITHUB_STEP_SUMMARY
    }
}

if ($Prepare) {
    Reset-Tool $Tool $Prepare
    exit 0
}

# Rebuild bench.json from the hyperfine files already in -Out, keeping its run details.
if ($Summarize) {
    $Out = (Resolve-Path $Out).Path
    $old = Get-Content (Join-Path $Out 'bench.json') -Raw | ConvertFrom-Json
    Write-Summary ([ordered]@{
            date = $old.date; run = $old.run; machine = $old.machine
            versions = $old.versions; apps = $old.apps
        })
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
        $command = "$(Get-BenchCommand $name) $($bench.args)"
        if ($bench.prepare) {
            # One untimed run with its output shown, which has to do its job: hyperfine only sees
            # the exit code, and a command that does nothing would look very fast.
            Reset-Tool $name $bench.prepare
            $exe, $arguments = $command -split ' '
            Invoke-WithoutPwshModules { & $exe @arguments }
            if ($LASTEXITCODE -ne 0) { throw "$command failed ($LASTEXITCODE)" }
            Assert-State $name $(if ($bench.name -eq 'install') { 'installed' } else { 'clean' })
            $hyperfine += '--prepare', ("pwsh -NoProfile -File $(ConvertTo-Slash $PSCommandPath) " +
                "-Prepare $($bench.prepare) -Tool $name -Apps $($Apps -join ',')")
        } else {
            $hyperfine += '--warmup', '1'
        }
        # The timed runs' output goes to a file (for both tools alike), to read when a check fails.
        $outFile = Join-Path $Out "$($bench.name)-$name.log"
        $hyperfine += '--output', (ConvertTo-Slash $outFile)
        Invoke-WithoutPwshModules { hyperfine @hyperfine $command }
        if ($LASTEXITCODE -ne 0) { throw "hyperfine failed for $name $($bench.args)" }
        # The timed command has to have done its job, or the time means nothing.
        try {
            if ($bench.name -eq 'install') { Assert-State $name 'installed' }
            if ($bench.name -eq 'uninstall') { Assert-State $name 'clean' }
        } catch {
            Write-Host "--- output of the timed runs ($outFile):"
            Get-Content $outFile -Tail 60 -ErrorAction SilentlyContinue
            throw
        }
        Write-Host '::endgroup::'
    }
}

# Each timed Scoop command starts Windows PowerShell; this is how long that alone takes, so the
# website can say how much of Scoop's time it is (an open PowerShell runs scoop in-process).
Write-Host '::group::Windows PowerShell start-up'
Invoke-WithoutPwshModules {
    hyperfine -N --warmup 1 --runs $Runs --export-json (Join-Path $Out 'startup.json') `
        --command-name 'powershell.exe start-up' 'powershell.exe -NoProfile -Command exit'
}
if ($LASTEXITCODE -ne 0) { throw 'hyperfine failed for the start-up baseline' }
Write-Host '::endgroup::'

$cpu =Get-CimInstance Win32_Processor | Select-Object -First 1
$computer = Get-CimInstance Win32_ComputerSystem
$runUrl = $null
if ($env:GITHUB_RUN_ID) {
    $runUrl = "$env:GITHUB_SERVER_URL/$env:GITHUB_REPOSITORY/actions/runs/$env:GITHUB_RUN_ID"
}
Write-Summary ([ordered]@{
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
    })
