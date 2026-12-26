param([int]$ParentId, [string]$InstallDir, [string]$Version)
$ErrorActionPreference = 'Stop'
try {
    Write-Host 'Waiting for ymtui to close...'
    $parent = Get-Process -Id $ParentId -ErrorAction SilentlyContinue
    if ($parent -and -not $parent.WaitForExit(30000)) { throw 'ymtui did not close in time. Update cancelled.' }
    & powershell.exe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $PSScriptRoot 'install-online.ps1') -InstallDir $InstallDir -Version $Version -NoPath
    if ($LASTEXITCODE -ne 0) { throw 'Update failed. Please retry later.' }
    Write-Host 'Update complete. You can start ymtui again.'
} catch {
    Write-Host "Update error: $($_.Exception.Message)" -ForegroundColor Red
} finally {
    # Delete only the unique helper directory created by the application.
    $resolved = [IO.Path]::GetFullPath($PSScriptRoot)
    $temp = [IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd('\') + '\'
    if ($resolved.StartsWith($temp, [StringComparison]::OrdinalIgnoreCase) -and (Split-Path $resolved -Leaf) -match '^ymtui-update-\d+-\d+$') {
        Remove-Item -LiteralPath $resolved -Recurse -Force -ErrorAction SilentlyContinue
    }
}
[void](Read-Host 'Press Enter to close')
