# Prelude for manifest scripts: the variables and Scoop helper functions scripts use.
# Helpers are adapted from Scoop (https://github.com/ScoopInstaller/Scoop, MIT/Unlicense),
# trimmed to what manifests in the known buckets call.

# gelato reads this script's output through a pipe, as UTF-8.
[Console]::OutputEncoding = [Text.Encoding]::UTF8

$app = $env:GELATO_APP
$version = $env:GELATO_VERSION
$dir = $env:GELATO_DIR
$original_dir = $env:GELATO_DIR
$persist_dir = $env:GELATO_PERSIST_DIR
$architecture = $env:GELATO_ARCH
$bucket = $env:GELATO_BUCKET
$cmd = $env:GELATO_CMD
$global = $false
$scoopdir = $env:GELATO_ROOT
$globaldir = "$env:ProgramData\scoop"
$cachedir = $env:GELATO_CACHE
$bucketsdir = "$scoopdir\buckets"
$fname = @($env:GELATO_FNAME -split '\|' | Where-Object { $_ })
if ($fname.Count -eq 1) { $fname = $fname[0] }
$manifest = Get-Content -Raw -LiteralPath $env:GELATO_MANIFEST | ConvertFrom-Json
$url = @($env:GELATO_URL -split '\|' | Where-Object { $_ })
if ($url.Count -eq 1) { $url = $url[0] }
elseif ($url.Count -eq 0) { $url = $manifest.url }

function info($msg) { Write-Host "INFO  $msg" -ForegroundColor DarkGray }
function warn($msg) { Write-Host "WARN  $msg" -ForegroundColor DarkYellow }
function error($msg) { Write-Host "ERROR $msg" -ForegroundColor DarkRed }
function success($msg) { Write-Host $msg -ForegroundColor DarkGreen }
function debug($obj) { }
function abort($msg, [int] $exit_code = 1) { Write-Host $msg -ForegroundColor Red; exit $exit_code }
function coalesce($a, $b) { if ($a) { return $a } $b }
function is_admin { ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator) }

function basedir($global) { if ($global) { return $globaldir } $scoopdir }
function appsdir($global) { "$(basedir $global)\apps" }
function shimdir($global) { "$(basedir $global)\shims" }
function modulesdir($global) { "$(basedir $global)\modules" }
function appdir($app, $global) { "$(appsdir $global)\$app" }
function versiondir($app, $version, $global) { "$(appdir $app $global)\current" }
function currentdir($app, $global) { "$(appdir $app $global)\current" }
function persistdir($app, $global) { "$(basedir $global)\persist\$app" }
function installed($app, $global) { Test-Path "$(appdir ($app -split '/')[-1] $global)\current" }

function fname($path) { Split-Path $path -Leaf }
function strip_ext($fname) { $fname -replace '\.[^\.]*$', '' }
function url_filename($url) { (Split-Path $url -Leaf).split('?') | Select-Object -First 1 }
function ensure($dir) {
    if (!(Test-Path -Path $dir)) { New-Item -Path $dir -ItemType Directory | Out-Null }
    Convert-Path -Path $dir
}
function fullpath($path) { $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($path) }
function Get-AbsolutePath { param([string] $Path) fullpath $Path }
function friendly_path($path) {
    $h = (Get-PSProvider 'FileSystem').Home
    if (!$h.EndsWith('\')) { $h += '\' }
    if ($h -eq '\') { return $path }
    return "$path" -replace ([Regex]::Escape($h)), '~\'
}
function is_in_dir($dir, $check) {
    $dir = (fullpath $dir).TrimEnd('\') + '\'
    (fullpath $check).StartsWith($dir, [StringComparison]::OrdinalIgnoreCase) -or ((fullpath $check) -ieq $dir.TrimEnd('\'))
}
function get_config($name, $default) {
    $file = if ($env:XDG_CONFIG_HOME) { "$env:XDG_CONFIG_HOME\scoop\config.json" } else { "$env:USERPROFILE\.config\scoop\config.json" }
    if (Test-Path $file) {
        $value = (Get-Content -Raw $file | ConvertFrom-Json).$($name.ToLowerInvariant())
        if ($null -ne $value) { return $value }
    }
    $default
}
function substitute($entity, [Hashtable] $params, [Bool] $regexEscape = $false) {
    if ($entity -is [Array]) { return $entity | ForEach-Object { substitute $_ $params $regexEscape } }
    $out = $entity
    $params.Keys | Sort-Object Length -Descending | ForEach-Object {
        $value = $params[$_]
        if ($regexEscape -and $null -ne $value) { $value = [Regex]::Escape($value) }
        $out = $out.Replace($_, $value)
    }
    $out
}

function Get-HelperPath {
    param([Parameter(Mandatory = $true)] [String] $Helper)
    # @() keeps a single candidate a list of pairs: PowerShell would unwrap it into its two strings.
    $candidates = @(switch ($Helper) {
        '7zip' { , @('7zip', '7z.exe') }
        'Lessmsi' { , @('lessmsi', 'lessmsi.exe') }
        'Innounp' { @('innounp-unicode', 'innounp.exe'), @('innounp', 'innounp.exe') }
        'Dark' { @('dark', 'dark.exe'), @('wixtoolset', 'wix.exe') }
        'Aria2' { , @('aria2', 'aria2c.exe') }
        'Git' { , @('git', 'cmd\git.exe') }
    })
    foreach ($c in $candidates) {
        $path = "$(currentdir $c[0])\$($c[1])"
        if (Test-Path $path) { return $path }
    }
    if ($Helper -eq 'Git') { return (Get-Command git -CommandType Application -TotalCount 1 -ErrorAction Ignore).Source }
}
function Test-HelperInstalled { param([String] $Helper) ![String]::IsNullOrWhiteSpace((Get-HelperPath -Helper $Helper)) }

function Invoke-ExternalCommand {
    param(
        [Parameter(Mandatory = $true, Position = 0)] [Alias('Path')] [String] $FilePath,
        [Parameter(Position = 1)] [Alias('Args')] [String[]] $ArgumentList,
        [Switch] $RunAs,
        [Switch] $Quiet,
        [Alias('Msg')] [String] $Activity,
        [Alias('cec')] [Hashtable] $ContinueExitCodes,
        [Alias('Log')] [String] $LogPath
    )
    if ($Activity) { Write-Host "$Activity " -NoNewline }
    $resolved = $FilePath
    if (![System.IO.Path]::IsPathRooted($FilePath)) {
        $local = Join-Path $PWD.ProviderPath $FilePath
        if (Test-Path -LiteralPath $local -PathType Leaf) {
            $resolved = [System.IO.Path]::GetFullPath($local)
        } else {
            $cmd = Get-Command $FilePath -CommandType Application -TotalCount 1 -ErrorAction Ignore
            if ($cmd) { $resolved = $cmd.Source }
        }
    }
    $psi = [System.Diagnostics.ProcessStartInfo]::new($resolved)
    $psi.WorkingDirectory = $PWD.ProviderPath
    # Quote arguments containing spaces unless they already carry quotes (like TARGETDIR="...").
    $quoted = $ArgumentList | ForEach-Object { if ($_ -match '\s' -and $_ -notmatch '"') { "`"$_`"" } else { $_ } }
    if ($quoted) { $psi.Arguments = $quoted -join ' ' }
    $capture = ($LogPath -or $Quiet) -and !$RunAs
    if ($RunAs) {
        $psi.UseShellExecute = $true
        $psi.Verb = 'RunAs'
    } else {
        $psi.UseShellExecute = $false
        $psi.CreateNoWindow = $true
        if ($capture) {
            $psi.RedirectStandardOutput = $true
            $psi.RedirectStandardError = $true
        }
    }
    $process = [System.Diagnostics.Process]::new()
    $process.StartInfo = $psi
    $out = ''
    $err = ''
    try {
        try { [void] $process.Start() } catch { error $_.Exception.Message; return $false }
        # Reading Handle forces .NET Framework to keep the process handle open so ExitCode is
        # never null after WaitForExit (Windows PowerShell 5.1 quirk).
        try { [void] $process.Handle } catch {}
        if ($capture) {
            $outTask = $process.StandardOutput.ReadToEndAsync()
            $errTask = $process.StandardError.ReadToEndAsync()
        }
        $process.WaitForExit()
        $exitCode = $process.ExitCode
        if ($capture) {
            if ($outTask.Wait(5000)) { $out = $outTask.Result }
            if ($errTask.Wait(5000)) { $err = $errTask.Result }
        }
    } finally {
        $process.Dispose()
    }
    if ($LogPath -and !$RunAs) {
        $resolvedLog = if ([System.IO.Path]::IsPathRooted($LogPath)) {
            $LogPath
        } else {
            [System.IO.Path]::GetFullPath((Join-Path $PWD.ProviderPath $LogPath))
        }
        $combined = if ($out -and $err) {
            if ($out.EndsWith("`n")) { "$out$err" } else { "$out`r`n$err" }
        } elseif ($err) {
            $err
        } else {
            $out
        }
        [System.IO.File]::WriteAllText($resolvedLog, $combined, [System.Text.UTF8Encoding]::new($false))
    }
    if ($exitCode -ne 0) {
        if ($ContinueExitCodes -and $ContinueExitCodes.ContainsKey($exitCode)) {
            warn $ContinueExitCodes[$exitCode]
            return $true
        }
        error "Exit code was $exitCode!"
        return $false
    }
    if ($Activity) { Write-Host 'done.' -ForegroundColor Green }
    return $true
}
function run($exe, $arg, $msg, $continue_exit_codes) {
    Invoke-ExternalCommand -FilePath $exe -ArgumentList $arg -Activity $msg -ContinueExitCodes $continue_exit_codes
}

function movedir($from, $to) {
    $from = $from.TrimEnd('\')
    $to = $to.TrimEnd('\')
    $output = robocopy.exe "$from" "$to" /e /move /njh /njs /nfl /ndl
    if ($LASTEXITCODE -ge 8) { throw "Could not find '$(fname $from)'! (error $LASTEXITCODE)" }
}

function Expand-7zipArchive {
    param(
        [Parameter(Mandatory = $true, Position = 0, ValueFromPipeline = $true)] [String] $Path,
        [Parameter(Position = 1)] [String] $DestinationPath = (Split-Path $Path),
        [String] $ExtractDir,
        [Parameter(ValueFromRemainingArguments = $true)] [String] $Switches,
        [ValidateSet('All', 'Skip', 'Rename')] [String] $Overwrite,
        [Switch] $Removal
    )
    $7z = Get-HelperPath -Helper 7zip
    if (!$7z) { abort '7-Zip is needed: gelato install 7zip' }
    $LogPath = "$(Split-Path $Path)\7zip.log"
    $DestinationPath = $DestinationPath.TrimEnd('\')
    $ArgList = @('x', $Path, "-o$DestinationPath", '-xr!*.nsis', '-y')
    $IsTar = ((strip_ext $Path) -match '\.tar$') -or ($Path -match '\.t[abgpx]z2?$')
    if (!$IsTar -and $ExtractDir) { $ArgList += "-ir!$ExtractDir\*" }
    if ($Switches) { $ArgList += (-split $Switches) }
    switch ($Overwrite) {
        'All' { $ArgList += '-aoa' }
        'Skip' { $ArgList += '-aos' }
        'Rename' { $ArgList += '-aou' }
    }
    if (!(Invoke-ExternalCommand $7z $ArgList -LogPath $LogPath)) {
        abort "Failed to extract files from $Path.`nLog file:`n  $(friendly_path $LogPath)"
    }
    if ($IsTar) {
        Invoke-ExternalCommand $7z @('l', $Path) -LogPath $LogPath | Out-Null
        $TarFile = (Select-String -Path $LogPath -Pattern '[^ ]*tar$').Matches.Value
        Expand-7zipArchive -Path "$DestinationPath\$TarFile" -DestinationPath $DestinationPath -ExtractDir $ExtractDir -Removal
    }
    if (!$IsTar -and $ExtractDir) {
        movedir "$DestinationPath\$ExtractDir" $DestinationPath | Out-Null
        $top = "$DestinationPath\$($ExtractDir -replace '[\\/].*')"
        if ((Get-ChildItem -Path $top -Force -ErrorAction Ignore).Count -eq 0) { Remove-Item -Path $top -Recurse -Force -ErrorAction Ignore }
    }
    if (Test-Path $LogPath) { Remove-Item $LogPath -Force }
    if ($Removal) {
        if (($Path -replace '.*\.([^\.]*)$', '$1') -eq '001') {
            Get-ChildItem "$($Path -replace '\.[^\.]*$', '').???" | Remove-Item -Force
        } else {
            Remove-Item $Path -Force
        }
    }
}

function Expand-MsiArchive {
    param(
        [Parameter(Mandatory = $true, Position = 0, ValueFromPipeline = $true)] [String] $Path,
        [Parameter(Position = 1)] [String] $DestinationPath = (Split-Path $Path),
        [String] $ExtractDir,
        [Parameter(ValueFromRemainingArguments = $true)] [String] $Switches,
        [Switch] $Removal
    )
    $DestinationPath = $DestinationPath.TrimEnd('\')
    if ($ExtractDir) {
        $OriDestinationPath = $DestinationPath
        $DestinationPath = "$DestinationPath\_tmp"
    }
    $LogPath = "$(Split-Path $Path)\msi.log"
    # gelato unpacks it natively when it can (msiexec takes seconds and runs one at a time);
    # extra msiexec switches need msiexec.
    $native = $false
    if (!$Switches) {
        & $env:GELATO_EXE expand-msi $Path "$DestinationPath\SourceDir" 2>&1 | Out-Null
        $native = $LASTEXITCODE -eq 0
        if (!$native -and (Test-Path "$DestinationPath\SourceDir")) { Remove-Item "$DestinationPath\SourceDir" -Recurse -Force }
    }
    if (!$native) {
        $ArgList = @('/a', "`"$Path`"", '/qn', "TARGETDIR=`"$DestinationPath\SourceDir`"", '/lwe', "`"$LogPath`"")
        if ($Switches) { $ArgList += (-split $Switches) }
        $ok = Use-Lock 'Local\gelato-msiexec' { Invoke-ExternalCommand 'msiexec.exe' $ArgList }
        if (!$ok) {
            abort "Failed to extract files from $Path.`nLog file:`n  $(friendly_path $LogPath)"
        }
    }
    if ($ExtractDir -and (Test-Path "$DestinationPath\SourceDir")) {
        movedir "$DestinationPath\SourceDir\$ExtractDir" $OriDestinationPath | Out-Null
        Remove-Item $DestinationPath -Recurse -Force
    } elseif ($ExtractDir) {
        movedir "$DestinationPath\$ExtractDir" $OriDestinationPath | Out-Null
        Remove-Item $DestinationPath -Recurse -Force
    } elseif (Test-Path "$DestinationPath\SourceDir") {
        movedir "$DestinationPath\SourceDir" $DestinationPath | Out-Null
    }
    if (($DestinationPath -ne (Split-Path $Path)) -and (Test-Path "$DestinationPath\$(fname $Path)")) {
        Remove-Item "$DestinationPath\$(fname $Path)" -Force
    }
    if (Test-Path $LogPath) { Remove-Item $LogPath -Force }
    if ($Removal) { Remove-Item $Path -Force }
}

function Expand-InnoArchive {
    param(
        [Parameter(Mandatory = $true, Position = 0, ValueFromPipeline = $true)] [String] $Path,
        [Parameter(Position = 1)] [String] $DestinationPath = (Split-Path $Path),
        [String] $ExtractDir,
        [Parameter(ValueFromRemainingArguments = $true)] [String] $Switches,
        [Switch] $Removal
    )
    $innounp = Get-HelperPath -Helper Innounp
    if (!$innounp) { abort 'innounp is needed: gelato install innounp' }
    $LogPath = "$(Split-Path $Path)\innounp.log"
    $ArgList = @('-x', "-d$DestinationPath", $Path, '-y')
    switch -Regex ($ExtractDir) {
        '^[^{].*' { $ArgList += "-c{app}\$ExtractDir" }
        '^{.*' { $ArgList += "-c$ExtractDir" }
        Default { $ArgList += '-c{app}' }
    }
    if ($Switches) { $ArgList += (-split $Switches) }
    if (!(Invoke-ExternalCommand $innounp $ArgList -LogPath $LogPath)) {
        abort "Failed to extract files from $Path.`nLog file:`n  $(friendly_path $LogPath)"
    }
    if (Test-Path $LogPath) { Remove-Item $LogPath -Force }
    if ($Removal) { Remove-Item $Path -Force }
}

function Expand-ZipArchive {
    param(
        [Parameter(Mandatory = $true, Position = 0, ValueFromPipeline = $true)] [String] $Path,
        [Parameter(Position = 1)] [String] $DestinationPath = (Split-Path $Path),
        [String] $ExtractDir,
        [Switch] $Removal
    )
    if ($ExtractDir) {
        $OriDestinationPath = $DestinationPath
        $DestinationPath = "$DestinationPath\_tmp"
    }
    $ProgressPreference = 'SilentlyContinue'
    Microsoft.PowerShell.Archive\Expand-Archive -Path $Path -DestinationPath $DestinationPath -Force
    if ($ExtractDir) {
        movedir "$DestinationPath\$ExtractDir" $OriDestinationPath | Out-Null
        Remove-Item $DestinationPath -Recurse -Force
    }
    if ($Removal) { Remove-Item $Path -Force }
}

function Expand-DarkArchive {
    param(
        [Parameter(Mandatory = $true, Position = 0, ValueFromPipeline = $true)] [String] $Path,
        [Parameter(Position = 1)] [String] $DestinationPath = (Split-Path $Path),
        [Parameter(ValueFromRemainingArguments = $true)] [String] $Switches,
        [Switch] $Removal
    )
    $DarkPath = Get-HelperPath -Helper Dark
    if (!$DarkPath) { abort 'dark is needed: gelato install dark' }
    $LogPath = "$(Split-Path $Path)\dark.log"
    $ArgList = if ((Split-Path $DarkPath -Leaf) -eq 'wix.exe') {
        @('burn', 'extract', $Path, '-out', $DestinationPath, '-outba', "$DestinationPath\UX")
    } else {
        @('-nologo', '-x', $DestinationPath, $Path)
    }
    if ($Switches) { $ArgList += (-split $Switches) }
    if (!(Invoke-ExternalCommand $DarkPath $ArgList -LogPath $LogPath)) {
        abort "Failed to extract files from $Path.`nLog file:`n  $(friendly_path $LogPath)"
    }
    if (Test-Path "$DestinationPath\WixAttachedContainer") {
        Rename-Item "$DestinationPath\WixAttachedContainer" 'AttachedContainer' -ErrorAction Ignore
    } elseif (Test-Path "$DestinationPath\AttachedContainer\a0") {
        $Xml = [xml](Get-Content -Raw "$DestinationPath\UX\manifest.xml" -Encoding utf8)
        $Xml.BurnManifest.UX.Payload | ForEach-Object { Rename-Item "$DestinationPath\UX\$($_.SourcePath)" $_.FilePath -ErrorAction Ignore }
        $Xml.BurnManifest.Payload | ForEach-Object { Rename-Item "$DestinationPath\AttachedContainer\$($_.SourcePath)" $_.FilePath -ErrorAction Ignore }
    }
    if (Test-Path $LogPath) { Remove-Item $LogPath -Force }
    if ($Removal) { Remove-Item $Path -Force }
}

# Environment variables (user scope). Changes hold gelato's environment mutex (env.rs): apps
# install in parallel, and two read-change-writes of PATH at once would lose one.
# The bodies run dot-sourced, so they see their caller's variables: these helpers' own names
# start with `__gelato` so as not to hide one (such as `$Name` in Set-EnvVar).
function Use-EnvLock([scriptblock] $__gelatoBody) { Use-Lock 'Local\gelato-environment' $__gelatoBody }
function Use-Lock([string] $__gelatoLock, [scriptblock] $__gelatoBody) {
    $__gelatoMutex = [System.Threading.Mutex]::new($false, $__gelatoLock)
    try { [void] $__gelatoMutex.WaitOne() } catch [System.Threading.AbandonedMutexException] { }
    try { . $__gelatoBody } finally { $__gelatoMutex.ReleaseMutex(); $__gelatoMutex.Dispose() }
}
# HKCU\Environment, or the key tests point GELATO_TEST_ENV_KEY at (as env.rs does).
function Get-EnvKey([switch] $Writable) {
    $name = if ($env:GELATO_TEST_ENV_KEY) { $env:GELATO_TEST_ENV_KEY } else { 'Environment' }
    if ($Writable) { (Get-Item -Path 'HKCU:').CreateSubKey($name) } else { (Get-Item -Path 'HKCU:').OpenSubKey($name) }
}
function Get-EnvVar {
    param([string] $Name, [switch] $Global)
    $key = Get-EnvKey
    if (!$key) { return $null }
    $key.GetValue($Name, $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
}
function Publish-EnvVar {
    # Signal gelato to perform one native WM_SETTINGCHANGE broadcast at exit instead of
    # compiling inline C# with Add-Type in every PowerShell hook.
    if ($env:GELATO_ENV_CHANGED_FILE) {
        Set-Content -LiteralPath $env:GELATO_ENV_CHANGED_FILE -Value '1'
    }
}
function Set-EnvVar {
    param([string] $Name, [string] $Value, [switch] $Global)
    Use-EnvLock {
        $key = Get-EnvKey -Writable
        if ($null -eq $Value -or $Value -eq '') {
            if ($key.GetValue($Name)) { $key.DeleteValue($Name) }
        } else {
            $kind = if ($Value.Contains('%')) { [Microsoft.Win32.RegistryValueKind]::ExpandString }
            elseif ($key.GetValue($Name)) { $key.GetValueKind($Name) }
            else { [Microsoft.Win32.RegistryValueKind]::String }
            $key.SetValue($Name, $Value, $kind)
        }
    }
    if (!$env:GELATO_TEST_ENV_KEY) { Publish-EnvVar }
}
function Split-PathLikeEnvVar {
    param([string[]] $Pattern, [string] $Path)
    if (!$Path) { return $null, $null }
    $splitPattern = $Pattern.Split(';', [System.StringSplitOptions]::RemoveEmptyEntries)
    $splitPath = $Path.Split(';', [System.StringSplitOptions]::RemoveEmptyEntries)
    $inPath = @()
    foreach ($p in $splitPattern) {
        $inPath += $splitPath.Where({ $_ -like $p })
        $splitPath = $splitPath.Where({ $_ -notlike $p })
    }
    return ($inPath -join ';'), ($splitPath -join ';')
}
function Add-Path {
    param([string[]] $Path, [string] $TargetEnvVar = 'PATH', [switch] $Global, [switch] $Force, [switch] $Quiet)
    Use-EnvLock {
        $inPath, $strippedPath = Split-PathLikeEnvVar $Path (Get-EnvVar -Name $TargetEnvVar)
        if (!$inPath -or $Force) { Set-EnvVar -Name $TargetEnvVar -Value ((@($Path) + $strippedPath) -join ';') }
    }
    $inPath, $strippedPath = Split-PathLikeEnvVar $Path $env:PATH
    if (!$inPath -or $Force) { $env:PATH = (@($Path) + $strippedPath) -join ';' }
}
function Remove-Path {
    param([string[]] $Path, [string] $TargetEnvVar = 'PATH', [switch] $Global, [switch] $Quiet, [switch] $PassThru)
    $inPath = Use-EnvLock {
        $inPath, $strippedPath = Split-PathLikeEnvVar $Path (Get-EnvVar -Name $TargetEnvVar)
        if ($inPath) { Set-EnvVar -Name $TargetEnvVar -Value $strippedPath }
        $inPath
    }
    $inSessionPath, $strippedPath = Split-PathLikeEnvVar $Path $env:PATH
    if ($inSessionPath) { $env:PATH = $strippedPath }
    if ($PassThru) { return $inPath }
}
function env($name, $global, $val) {
    if ($PSBoundParameters.ContainsKey('val')) { Set-EnvVar -Name $name -Value $val } else { Get-EnvVar -Name $name }
}
function add_first_in_path($dir, $global) { Add-Path -Path $dir -Force }
function remove_from_path($dir, $global) { Remove-Path -Path $dir }

# Shims and shortcuts, for scripts that make extra ones.
function shim($path, $global, $name, $arg) {
    & $env:GELATO_EXE shim add (coalesce $name (strip_ext (fname $path))) $path -- @($arg | Where-Object { $_ })
    if ($LASTEXITCODE) { abort "Can't shim '$path'." }
}
function rm_shim($name, $shimdir, $app) { & $env:GELATO_EXE shim rm $name | Out-Null }
function shortcut_folder($global) {
    ensure ([System.IO.Path]::Combine([Environment]::GetFolderPath('StartMenu'), 'Programs', 'Scoop Apps'))
}
function startmenu_shortcut([System.IO.FileInfo] $target, $shortcutName, $arguments, [System.IO.FileInfo] $icon, $global) {
    if (!$target.Exists) { error "Creating shortcut for $shortcutName failed: Couldn't find $target"; return }
    $folder = shortcut_folder $global
    $subdirectory = [System.IO.Path]::GetDirectoryName($shortcutName)
    if ($subdirectory) { ensure ([System.IO.Path]::Combine($folder, $subdirectory)) | Out-Null }
    $link = (New-Object -ComObject WScript.Shell).CreateShortcut("$folder\$shortcutName.lnk")
    $link.TargetPath = $target.FullName
    $link.WorkingDirectory = $target.DirectoryName
    if ($arguments) { $link.Arguments = $arguments }
    if ($icon -and $icon.Exists) { $link.IconLocation = $icon.FullName }
    $link.Save()
}

Set-Location -LiteralPath $env:GELATO_CWD
