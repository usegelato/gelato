# Regenerates version-pairs.tsv: pairs of real manifest versions, ordered by Scoop's own
# Compare-Version. Needs a Scoop installation with some buckets.
#   pwsh -NoProfile -File gen-version-pairs.ps1 [-Scoop ~\scoop] [-Count 1500]
param(
    [string] $Scoop = "$env:USERPROFILE\scoop",
    [int] $Count = 1500
)
$ErrorActionPreference = 'Stop'
function get_config { $null } # Compare-Version reads 'update_nightly' only
. "$Scoop\apps\scoop\current\lib\versions.ps1"

$versions = Get-ChildItem "$Scoop\buckets\*\bucket\*.json" |
    ForEach-Object { (Get-Content $_ -Raw | ConvertFrom-Json).version } |
    Sort-Object -Unique
$random = [System.Random]::new(42)
$lines = foreach ($i in 1..$Count) {
    $a = $versions[$random.Next($versions.Count)]
    # Half the pairs share a prefix with the first version, so they get past the first part.
    $b = if ($i % 2) { $versions[$random.Next($versions.Count)] } else {
        $prefix = $a.Substring(0, [Math]::Min(2, $a.Length))
        $similar = @($versions | Where-Object { $_.StartsWith($prefix) })
        $similar[$random.Next($similar.Count)]
    }
    # Compare-Version returns sign(Difference - Reference); the fixture stores sign(a - b).
    $result = Compare-Version -ReferenceVersion $b -DifferenceVersion $a
    if ($null -eq $result) { $result = 0 }
    "$a`t$b`t$result"
}
$lines | Set-Content -Encoding utf8NoBOM "$PSScriptRoot\version-pairs.tsv"
