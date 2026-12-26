param([switch]$RequireAudio)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$sourceRoot = Split-Path -Parent $PSScriptRoot
$testRoot = Join-Path $sourceRoot ('target\package-smoke-' + [guid]::NewGuid().ToString('N'))
$testDir = Join-Path $testRoot 'installed with spaces'
$zipSource = Join-Path $sourceRoot 'dist\ymtui-windows-x64.zip'
$beforeUser = [Environment]::GetEnvironmentVariable('Path', 'User')
$beforeProcess = $env:Path
$beforeAppData = $env:APPDATA
$badChecksum = $false
# Exercise the real online installer against the locally built release assets.
function Invoke-RestMethod {
    param($Uri, $Headers)
    return [pscustomobject]@{
        tag_name = 'v-test'
        assets = @(
            [pscustomobject]@{ name = 'ymtui-windows-x64.zip'; browser_download_url = 'https://test.invalid/package' },
            [pscustomobject]@{ name = 'ymtui-windows-x64.zip.sha256'; browser_download_url = 'https://test.invalid/hash' }
        )
    }
}
function Invoke-WebRequest {
    param([switch]$UseBasicParsing, $Uri, $OutFile)
    if ($Uri -eq 'https://test.invalid/package') { Copy-Item -LiteralPath $zipSource -Destination $OutFile }
    elseif ($badChecksum) { Set-Content -LiteralPath $OutFile -Value ('0' * 64) }
    else { Copy-Item -LiteralPath "$zipSource.sha256" -Destination $OutFile }
}
New-Item -ItemType Directory -Path $testRoot | Out-Null
try {
    $env:APPDATA = Join-Path $testRoot 'appdata'
    $configDir = Join-Path $env:APPDATA 'ymusic-spotatui'
    New-Item -ItemType Directory -Path $configDir -Force | Out-Null
    $tokenPath = Join-Path $configDir 'token'
    $settingsPath = Join-Path $configDir 'settings.json'
    Set-Content -LiteralPath $tokenPath -Value 'upgrade-test-token'
    Set-Content -LiteralPath $settingsPath -Value '{"volume":149}'
    $tokenHash = (Get-FileHash -LiteralPath $tokenPath).Hash
    $settingsHash = (Get-FileHash -LiteralPath $settingsPath).Hash
    Push-Location -LiteralPath $testRoot
    try {
        & (Join-Path $sourceRoot 'install-online.ps1') -InstallDir $testDir -NoPath
        if (Get-ChildItem -LiteralPath $testDir -Filter '*.dll') { throw 'Clean install contains audio DLLs.' }
        $legacyFiles = @('libmpv-2.dll', 'old-audio-dependency.dll', 'LICENSE-mpv-GPL', 'THIRD-PARTY.txt')
        foreach ($name in ($legacyFiles + 'keep.dll')) {
            Set-Content -LiteralPath (Join-Path $testDir $name) -Value 'fixture'
        }
        $manifest = Join-Path $testDir 'install.json'
        $old = Get-Content -LiteralPath $manifest -Raw | ConvertFrom-Json
        $old.files = @($old.files) + $legacyFiles
        $old.version = 'ymtui 1.1.0'
        $old | ConvertTo-Json | Set-Content -LiteralPath $manifest
        & (Join-Path $sourceRoot 'install-online.ps1') -InstallDir $testDir -NoPath
    } finally { Pop-Location }
    foreach ($name in $legacyFiles) {
        if (Test-Path -LiteralPath (Join-Path $testDir $name)) { throw "Upgrade left obsolete file: $name" }
    }
    if ((Get-FileHash -LiteralPath $tokenPath).Hash -ne $tokenHash -or
        (Get-FileHash -LiteralPath $settingsPath).Hash -ne $settingsHash) {
        throw 'Upgrade changed saved account or preferences.'
    }
    & (Join-Path $testDir 'ymtui.exe') --version
    if ($LASTEXITCODE -ne 0) { throw 'Installed binary failed.' }
    if ($RequireAudio) {
        & (Join-Path $testDir 'ymtui.exe') --check-audio
        if ($LASTEXITCODE -ne 0) { throw 'Built-in audio output failed.' }
    }
    $badChecksum = $true
    $rejected = $false
    try { & (Join-Path $sourceRoot 'install-online.ps1') -InstallDir $testDir -NoPath }
    catch { if ($_.Exception.Message -match 'SHA256 verification failed') { $rejected = $true } else { throw } }
    if (-not $rejected) { throw 'Invalid checksum was accepted.' }
    $sentinel = Join-Path $testDir 'keep.txt'
    Set-Content -LiteralPath $sentinel -Value 'keep'
    & (Join-Path $testDir 'uninstall.ps1') -NoPath
    if (-not (Test-Path -LiteralPath $sentinel)) { throw 'Uninstall removed unrelated file.' }
    if (-not (Test-Path -LiteralPath (Join-Path $testDir 'keep.dll'))) { throw 'Upgrade or uninstall removed an unowned DLL.' }
    if ($beforeUser -cne [Environment]::GetEnvironmentVariable('Path', 'User') -or $beforeProcess -cne $env:Path) { throw 'NoPath changed PATH.' }
    Write-Host 'PASS: clean install, upgrade from bundled audio, account and preferences, checksum rejection, uninstall and NoPath.'
} finally {
    $env:APPDATA = $beforeAppData
    $resolvedTest = [IO.Path]::GetFullPath($testRoot)
    $targetRoot = [IO.Path]::GetFullPath((Join-Path $sourceRoot 'target')).TrimEnd('\') + '\'
    if ($resolvedTest.StartsWith($targetRoot, [StringComparison]::OrdinalIgnoreCase) -and (Split-Path $resolvedTest -Leaf) -match '^package-smoke-[a-f0-9]{32}$') {
        Remove-Item -LiteralPath $resolvedTest -Recurse -Force
    }
}
