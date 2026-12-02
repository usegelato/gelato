# Line coverage of all tests. Fails when the total or any single file is below the minimum:
# a well-covered total can hide an untested module. `just coverage-html` shows the lines.
param([int]$Minimum = 80)
$ErrorActionPreference = 'Stop'

cargo llvm-cov --workspace --json --summary-only --output-path target/coverage.json
if ($LASTEXITCODE) { exit $LASTEXITCODE }

$data = (Get-Content target/coverage.json -Raw | ConvertFrom-Json).data[0]
$root = (Get-Location).Path + '\'
$files = $data.files | ForEach-Object {
    [pscustomobject]@{
        File    = $_.filename.Replace($root, '')
        Lines   = $_.summary.lines.count
        Missed  = $_.summary.lines.count - $_.summary.lines.covered
        Percent = [math]::Round($_.summary.lines.percent, 1)
    }
}
$files | Sort-Object Percent | Format-Table -AutoSize | Out-Host
$total = [math]::Round($data.totals.lines.percent, 1)
"Total: $total %"

$low = @($files | Where-Object Percent -lt $Minimum)
if ($total -lt $Minimum -or $low.Count -gt 0) {
    $names = ($low | ForEach-Object { "$($_.File) ($($_.Percent) %)" }) -join ', '
    Write-Host "Line coverage below $Minimum %: $(if ($low) { $names } else { "total ($total %)" })" -ForegroundColor Red
    exit 1
}
