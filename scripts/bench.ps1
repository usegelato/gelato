<#
Times Gelato against Scoop on one machine: listing, searching, showing info, installing,
uninstalling and updating a fixed set of apps. Downloads are cached before anything is timed (and
restored before every install), so the network isn't part of the numbers - except in `update *`,
which, as in real use, first fetches the buckets from GitHub: before each run the Main bucket is
rewound -BehindDays and the apps installed at that commit's (older) versions. Each tool gets its
own root folder, cache and config. Writes hyperfine's JSON for every command, and a summary,
bench.json, to -Out.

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
    # How far behind the Main bucket (and so the apps) are before each `update *`.
    [int] $BehindDays = 30,
    # A gelato.exe to benchmark instead of the latest release (its `setup` puts it in place).
    [string] $GelatoBuild = '',
    # What -GelatoBuild was built from, for bench.json.
    [string] $GelatoRef = '',
    # Internal: hyperfine's --prepare calls the script back with these to reset a tool's root.
    [ValidateSet('', 'clean', 'installed', 'outdated', 'nocache')] [string] $Prepare = '',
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

# Points SCOOP, SCOOP_CACHE and XDG_CONFIG_HOME (all read by both tools) at the tool's own folders,
# so neither sees the other's config.json, where `last_update` lives.
function Use-Tool([string] $Name) {
    $env:SCOOP = Get-Root $Name
    $env:SCOOP_CACHE = Join-Path (Get-Root $Name) 'cache'
    $env:XDG_CONFIG_HOME = Join-Path (Get-Root $Name) 'config'
}

# Sets `last_update`: both tools refresh themselves and their buckets before installing or
# updating apps when it's over 3 hours old.
function Set-LastUpdate([datetime] $When) {
    $dir = Join-Path $env:XDG_CONFIG_HOME 'scoop'
    $file = Join-Path $dir 'config.json'
    $config = if (Test-Path $file) { Get-Content $file -Raw | ConvertFrom-Json } else { [pscustomobject]@{} }
    $config | Add-Member -Force NoteProperty last_update $When.ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ss.fffK')
    New-Item -ItemType Directory -Force $dir | Out-Null
    # No BOM: gelato's JSON parser refuses one.
    [IO.File]::WriteAllText($file, ($config | ConvertTo-Json -Depth 8), [Text.UTF8Encoding]::new($false))
}

function Invoke-Git([string[]] $Arguments) {
    $result = git @Arguments
    if ($LASTEXITCODE -ne 0) { throw "git $Arguments failed ($LASTEXITCODE)" }
    $result
}

# The Main bucket: a normal clone in Scoop (it reads HEAD), a bare shallow one in gelato (it reads
# origin/HEAD, which its fetch moves).
function Get-Bucket([string] $Name) { Join-Path (Get-Root $Name) 'buckets\main' }

function Get-BucketCommit([string] $Name) {
    $dir = Get-Bucket $Name
    if (Test-Path (Join-Path $dir '.git')) { return Invoke-Git @('-C', $dir, 'rev-parse', 'HEAD') }
    $origin = git -C $dir rev-parse --verify -q refs/remotes/origin/HEAD
    if ($LASTEXITCODE -eq 0) { return $origin }
    Invoke-Git @('-C', $dir, 'rev-parse', 'HEAD')
}

# Rewinds the bucket to $Sha (fetching that one commit the first time), locally and as each tool
# keeps it, so its next fetch is a normal one from there.
function Set-BucketCommit([string] $Name, [string] $Sha) {
    $dir = Get-Bucket $Name
    git -C $dir cat-file -e "$Sha^{commit}" 2>$null
    if ($LASTEXITCODE -ne 0) {
        Invoke-Git @('-C', $dir, 'fetch', '-q', '--depth', '1', 'origin', $Sha) | Out-Null
    }
    if (Test-Path (Join-Path $dir '.git')) {
        Invoke-Git @('-C', $dir, 'reset', '-q', '--hard', $Sha) | Out-Null
    } else {
        Invoke-Git @('-C', $dir, 'update-ref', 'refs/remotes/origin/HEAD', $Sha) | Out-Null
        Invoke-Git @('-C', $dir, 'update-ref', 'HEAD', $Sha) | Out-Null
    }
    $global:LASTEXITCODE = 0
}

# Installed version of each benchmarked app, from the manifest in `current`: gelato's is a real
# folder with scoop-manifest.json, Scoop's a link to a version folder with manifest.json.
function Get-AppVersions([string] $Name) {
    $versions = [ordered]@{}
    foreach ($app in $Apps) {
        $current = Join-Path (Get-Root $Name) "apps\$app\current"
        $manifest = 'scoop-manifest.json', 'manifest.json' |
            ForEach-Object { Join-Path $current $_ } | Where-Object { Test-Path $_ } | Select-Object -First 1
        $versions[$app] = if ($manifest) { (Get-Content $manifest -Raw | ConvertFrom-Json).version } else { $null }
    }
    $versions
}

$oldCommitFile = Join-Path $work 'old-commit.txt'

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
    if (($State -in 'clean', 'outdated') -and $installed) {
        & (Get-ToolExe $Name) uninstall @installed *>> $prepareLog
        "exit $LASTEXITCODE" | Add-Content $prepareLog
    }
    if ($State -eq 'nocache') {
        # A cold download: nothing cached, and no bucket refresh first.
        if (Test-Path $env:SCOOP_CACHE) { Remove-Item -Recurse -Force (Join-Path $env:SCOOP_CACHE '*') }
        Set-LastUpdate (Get-Date)
        return
    }
    Copy-Folder (Join-Path $work "$Name-cache") $env:SCOOP_CACHE
    if ($State -eq 'installed') {
        $missing = @($Apps | Where-Object { $_ -notin $installed })
        if ($missing) {
            & (Get-ToolExe $Name) install @missing *>> $prepareLog
            "exit $LASTEXITCODE" | Add-Content $prepareLog
        }
    }
    if ($State -eq 'outdated') {
        # The apps as they were -BehindDays ago, the bucket still there and due a refresh.
        $old = (Get-Content $oldCommitFile -Raw).Trim()
        Set-BucketCommit $Name $old
        Set-LastUpdate (Get-Date)
        & (Get-ToolExe $Name) install @Apps *>> $prepareLog
        "exit $LASTEXITCODE" | Add-Content $prepareLog
        # Keep the old versions' downloads, and put back the new ones gelato's install pruned.
        Copy-Folder $env:SCOOP_CACHE (Join-Path $work "$Name-cache")
        Copy-Folder (Join-Path $work "$Name-cache") $env:SCOOP_CACHE
        Set-LastUpdate (Get-Date).AddDays(-2)
        if ((Get-BucketCommit $Name) -ne $old) { throw "$Name's bucket isn't at $old" }
        "versions: $((Get-AppVersions $Name).Values -join ' ')" | Add-Content $prepareLog
        $State = 'installed'
    }
    Assert-State $Name $State
}

# After `update *`: the bucket moved on and the apps are at its versions.
function Assert-Updated([string] $Name) {
    $old = (Get-Content $oldCommitFile -Raw).Trim()
    if ((Get-BucketCommit $Name) -eq $old) { throw "$Name update * didn't fetch the bucket" }
    Assert-State $Name 'installed'
}

$appList = $Apps -join ' '
$benchmarks = @(
    @{ name = 'list'; args = 'list'; runs = $Runs }
    @{ name = 'search'; args = 'search ripgrep'; runs = $Runs }
    @{ name = 'info'; args = 'info git'; runs = $Runs }
    @{ name = 'install'; args = "install $appList"; runs = $SlowRuns; prepare = 'clean' }
    @{ name = 'uninstall'; args = "uninstall $appList"; runs = $SlowRuns; prepare = 'installed' }
    @{ name = 'update'; args = 'update *'; runs = $SlowRuns; prepare = 'outdated' }
    # Over the network: varies with the servers more than anything else timed here.
    @{ name = 'download'; args = "download $appList"; runs = $SlowRuns; prepare = 'nocache' }
)

# Every app's download is in the cache (gelato's `download` adds dependencies' too).
function Assert-Downloaded([string] $Name) {
    $files = @(Get-ChildItem $env:SCOOP_CACHE -File -ErrorAction SilentlyContinue |
            Where-Object { $_.Name -notlike '*.download' -and $_.Name -notlike '*.aria2' })
    $missing = @($Apps | Where-Object { $app = $_; -not ($files | Where-Object Name -like "$app#*") })
    if ($missing) { throw "$Name download didn't fetch: $($missing -join ', ')" }
}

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
        # Results from before a benchmark existed (with -Summarize) just leave it out.
        if (-not (Test-Path (Join-Path $Out "$($bench.name)-gelato.json"))) { continue }
        $row = [ordered]@{ name = $bench.name; command = $bench.args }
        foreach ($name in $tools) {
            $row[$name] = Get-Stat (Join-Path $Out "$($bench.name)-$name.json")
        }
        # Scoop with aria2 installed, which it then downloads with (download only).
        $aria2 = Join-Path $Out "$($bench.name)-scoop-aria2.json"
        if (Test-Path $aria2) { $row.scoopAria2 = Get-Stat $aria2 }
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
            versions = $old.versions; apps = $old.apps; update = $old.update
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
if ($GelatoBuild) {
    Write-Host "Replacing the release with $GelatoBuild ($GelatoRef)"
    & $GelatoBuild setup
    if ($LASTEXITCODE -ne 0) { throw "$GelatoBuild setup failed ($LASTEXITCODE)" }
}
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

# The Main bucket -BehindDays ago: `update *` starts from there. Both tools' buckets must be git
# clones for that (Scoop's installer can leave an unpacked zip).
Write-Host '::group::Find the Main bucket as it was'
$until = (Get-Date).ToUniversalTime().AddDays(-$BehindDays).ToString('yyyy-MM-ddTHH:mm:ssZ')
$headers = @{}
if ($env:GITHUB_TOKEN) { $headers.Authorization = "Bearer $env:GITHUB_TOKEN" }
$oldCommit = @(Invoke-RestMethod -Headers $headers `
        "https://api.github.com/repos/ScoopInstaller/Main/commits?until=$until&per_page=1")[0]
Set-Content $oldCommitFile $oldCommit.sha
Write-Host "Main at $($oldCommit.sha), $($oldCommit.commit.committer.date)"
foreach ($name in $tools) {
    Use-Tool $name
    $bucket = Get-Bucket $name
    if (-not (Test-Path (Join-Path $bucket '.git')) -and -not (Test-Path (Join-Path $bucket 'HEAD'))) {
        Write-Host "$name's Main bucket isn't a git clone; adding it again"
        Invoke-Tool $name @('bucket', 'rm', 'main')
        Invoke-Tool $name @('bucket', 'add', 'main')
    }
    Write-Host "$name's Main bucket: $(Get-BucketCommit $name)"
}
Write-Host '::endgroup::'
$updates = [ordered]@{}

# The timed command has to have done its job, or the time means nothing.
function Assert-After([string] $Name, [string] $Bench) {
    switch ($Bench) {
        'install' { Assert-State $Name 'installed' }
        'uninstall' { Assert-State $Name 'clean' }
        'update' { Assert-Updated $Name }
        'download' { Assert-Downloaded $Name }
    }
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
            $before = Get-AppVersions $name
            $exe, $arguments = $command -split ' '
            Invoke-WithoutPwshModules { & $exe @arguments }
            if ($LASTEXITCODE -ne 0) { throw "$command failed ($LASTEXITCODE)" }
            Assert-After $name $bench.name
            # Keep whatever it downloaded (the new versions, for update) for the timed runs.
            Copy-Folder $env:SCOOP_CACHE (Join-Path $work "$name-cache")
            if ($bench.name -eq 'update') {
                $after = Get-AppVersions $name
                $updates[$name] = @($Apps | Where-Object { $before[$_] -ne $after[$_] } | ForEach-Object {
                        [ordered]@{ app = $_; from = $before[$_]; to = $after[$_] }
                    })
                Write-Host "Updated: $(($updates[$name] | ForEach-Object { "$($_.app) $($_.from) -> $($_.to)" }) -join ', ')"
                if (-not $updates[$name]) { throw "$name update * updated nothing; try a larger -BehindDays" }
            }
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
        try {
            Assert-After $name $bench.name
        } catch {
            Write-Host "--- output of the timed runs ($outFile):"
            Get-Content $outFile -Tail 60 -ErrorAction SilentlyContinue
            throw
        }
        Write-Host '::endgroup::'
    }
}

# Scoop downloads with aria2 once it's installed (several connections per file, several files at
# once): the reference for what gelato's downloads could reach. Installed last, so nothing above
# used it.
Write-Host '::group::scoop download with aria2'
Use-Tool scoop
Invoke-Tool scoop @('install', 'aria2')
$command = "$(Get-BenchCommand scoop) download $appList"
Reset-Tool scoop 'nocache'
$exe, $arguments = $command -split ' '
Invoke-WithoutPwshModules { & $exe @arguments }
if ($LASTEXITCODE -ne 0) { throw "$command failed ($LASTEXITCODE)" }
Assert-Downloaded scoop
$outFile = Join-Path $Out 'download-scoop-aria2.log'
Invoke-WithoutPwshModules {
    hyperfine -N --runs $SlowRuns --export-json (Join-Path $Out 'download-scoop-aria2.json') `
        --command-name "scoop+aria2 download $appList" --output (ConvertTo-Slash $outFile) `
        --prepare ("pwsh -NoProfile -File $(ConvertTo-Slash $PSCommandPath) -Prepare nocache " +
            "-Tool scoop -Apps $($Apps -join ',')") `
        $command
}
if ($LASTEXITCODE -ne 0) { throw 'hyperfine failed for scoop+aria2 download' }
Assert-Downloaded scoop
Write-Host '::endgroup::'

# Where the time goes: one untimed install from cache and one cold download per tool, every line
# of output stamped with the seconds since the start. Gelato's --verbose adds each step's time.
function Write-Breakdown([string] $Name, [string] $What, [string[]] $Arguments) {
    $log = Join-Path $Out "breakdown-$Name-$What.log"
    Write-Host "::group::Breakdown: $Name $($Arguments -join ' ')"
    $clock = [Diagnostics.Stopwatch]::StartNew()
    Invoke-WithoutPwshModules {
        & (Get-ToolExe $Name) @Arguments 2>&1 | ForEach-Object {
            '[{0,7:N2}s] {1}' -f $clock.Elapsed.TotalSeconds, $_
        } | Tee-Object -FilePath $log
    }
    '[{0,7:N2}s] exit {1}' -f $clock.Elapsed.TotalSeconds, $LASTEXITCODE | Tee-Object -FilePath $log -Append
    Write-Host '::endgroup::'
}
foreach ($name in $tools) {
    $verbose = if ($name -eq 'gelato') { @('--verbose') } else { @() }
    Reset-Tool $name 'clean'
    Write-Breakdown $name 'install' (@('install') + $Apps + $verbose)
    Reset-Tool $name 'nocache'
    Write-Breakdown $name 'download' (@('download') + $Apps + $verbose)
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

# Both tools should have updated the same apps to the same versions. Only a commit landing in Main
# between their fetches could make them differ; say so rather than fail.
if ($updates.scoop -and $updates.gelato) {
    $scoopTo = ($updates.scoop | ForEach-Object { "$($_.app)=$($_.to)" }) -join ' '
    $gelatoTo = ($updates.gelato | ForEach-Object { "$($_.app)=$($_.to)" }) -join ' '
    if ($scoopTo -ne $gelatoTo) { Write-Host "::warning::update * differed: scoop $scoopTo; gelato $gelatoTo" }
}

$cpu = Get-CimInstance Win32_Processor | Select-Object -First 1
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
        gelatoBuild = if ($GelatoBuild) { $GelatoRef } else { $null }
        apps = $Apps
        update = [ordered]@{
            behindDays = $BehindDays
            from = $oldCommit.sha
            fromDate = $oldCommit.commit.committer.date
            apps = @($updates.gelato)
        }
    })
