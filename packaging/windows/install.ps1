$ErrorActionPreference = 'Stop'
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

$architectureCode = Get-CimInstance -ClassName Win32_Processor |
    Select-Object -First 1 -ExpandProperty Architecture
$architecture = switch ($architectureCode) {
    9 { 'x64' }
    12 { 'arm64' }
    default { throw "Unsupported Windows processor architecture: $architectureCode" }
}

$release = Invoke-RestMethod -Uri 'https://api.github.com/repos/acourtiol/sonafolio/releases/latest' `
    -Headers @{ 'User-Agent' = 'Sonafolio-Installer'; Accept = 'application/vnd.github+json' } -TimeoutSec 30
if ($release.draft -or $release.prerelease -or $release.tag_name -notmatch '^v(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$') {
    throw 'GitHub did not return a stable Sonafolio release.'
}

$version = $release.tag_name.Substring(1)
$name = "Sonafolio-$version-windows-$architecture.exe"
$expectedUrl = "https://github.com/acourtiol/sonafolio/releases/download/$($release.tag_name)/$name"
$expectedChecksumsUrl = "https://github.com/acourtiol/sonafolio/releases/download/$($release.tag_name)/SHA256SUMS"
$installerAssets = @($release.assets | Where-Object { $_.name -ceq $name })
$checksumAssets = @($release.assets | Where-Object { $_.name -ceq 'SHA256SUMS' })
if ($installerAssets.Count -ne 1 -or $checksumAssets.Count -ne 1 -or
    $installerAssets[0].browser_download_url -cne $expectedUrl -or
    $checksumAssets[0].browser_download_url -cne $expectedChecksumsUrl) {
    throw "The stable release is missing the expected Windows $architecture installer or checksum list."
}

$work = Join-Path ([IO.Path]::GetTempPath()) ("sonafolio-install-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $work | Out-Null
try {
    $sumsPath = Join-Path $work 'SHA256SUMS'
    $installerPath = Join-Path $work $name
    Invoke-WebRequest -UseBasicParsing -Uri $checksumAssets[0].browser_download_url -OutFile $sumsPath -TimeoutSec 1800
    Invoke-WebRequest -UseBasicParsing -Uri $installerAssets[0].browser_download_url -OutFile $installerPath -TimeoutSec 1800

    $expectedHashes = @(
        Get-Content -LiteralPath $sumsPath | ForEach-Object {
            if ($_ -match '^([0-9a-fA-F]{64})[ \t]+\*?(.+?)\s*$' -and $Matches[2] -ceq $name) {
                $Matches[1].ToLowerInvariant()
            }
        }
    )
    if ($expectedHashes.Count -ne 1) { throw "SHA256SUMS must contain one entry for $name." }
    $actual = (Get-FileHash -LiteralPath $installerPath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actual -cne $expectedHashes[0]) { throw 'The downloaded installer failed SHA-256 verification; it was not started.' }

    Write-Output "Verified Sonafolio $version for Windows $architecture. Starting Setup."
    $setup = Start-Process -FilePath $installerPath -Wait -PassThru
    if ($setup.ExitCode -ne 0) { throw "Sonafolio Setup exited with code $($setup.ExitCode)." }
}
finally {
    Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
}
