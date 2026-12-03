param(
    [Parameter(Mandatory = $true)]
    [string] $ReleaseDirectory,
    [Parameter(Mandatory = $true)]
    [string] $OutputZip,
    [string] $VpkOutputDirectory,
    [string] $ReleaseVersion,
    [string] $ChannelName,
    [string] $SignParams
)

$ErrorActionPreference = 'Stop'
$release = (Resolve-Path -LiteralPath $ReleaseDirectory).Path
$output = [IO.Path]::GetFullPath($OutputZip)
$desktopManifest = Join-Path $PSScriptRoot '..\..\crates\desktop\Cargo.toml'
$manifestText = Get-Content -LiteralPath $desktopManifest -Raw
if ([string]::IsNullOrWhiteSpace($ReleaseVersion)) {
    $versionMatch = [regex]::Match($manifestText, '(?m)^version\s*=\s*"(?<version>[^"]+)"\s*$')
    if (-not $versionMatch.Success) {
        throw "Could not read the desktop package version from $desktopManifest"
    }
    $ReleaseVersion = $versionMatch.Groups['version'].Value
}
if ($ReleaseVersion -notmatch '^\d+\.\d+\.\d+$') {
    throw "ReleaseVersion must be three numeric components (for example 0.1.0): $ReleaseVersion"
}
$runtime = 'win-x64'
if ($ChannelName -and $ChannelName -notmatch '\A[A-Za-z0-9][A-Za-z0-9.-]{0,59}\z') {
    throw "Invalid Velopack channel name: $ChannelName"
}
$channel = if ([string]::IsNullOrWhiteSpace($ChannelName)) { $runtime } else { "$ChannelName-$runtime" }
$root = Join-Path ([IO.Path]::GetTempPath()) ("localscribe-preview-" + [guid]::NewGuid().ToString('N'))
$app = Join-Path $root 'Sonafolio'
$runtimeSource = Join-Path $release 'runtimes\whisper\vulkan'
$cpuRuntimeSource = Join-Path $release 'runtimes\whisper\cpu'
$speakersSource = Join-Path $release 'runtimes\speakers'
$extensionSource = Join-Path $PSScriptRoot '..\..\browser\chrome'

try {
    foreach ($required in @(
        (Join-Path $release 'localscribe-desktop.exe'),
        (Join-Path $release 'localscribe-speaker-helper.exe'),
        (Join-Path $release 'localscribe-browser-host.exe'),
        (Join-Path $release 'localscribe-mcp.exe'),
        (Join-Path $cpuRuntimeSource 'whisper-cli.exe'),
        (Join-Path $cpuRuntimeSource 'whisper.cpp-LICENSE'),
        (Join-Path $runtimeSource 'whisper-cli.exe'),
        (Join-Path $runtimeSource 'whisper.cpp-LICENSE'),
        (Join-Path $speakersSource 'lib\onnxruntime.dll'),
        (Join-Path $speakersSource 'lib\onnxruntime_providers_shared.dll'),
        (Join-Path $speakersSource 'lib\sherpa-onnx-c-api.dll'),
        (Join-Path $speakersSource 'models\sherpa-onnx-pyannote-segmentation-3-0\model.onnx'),
        (Join-Path $speakersSource 'models\3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx'),
        (Join-Path $speakersSource 'THIRD_PARTY_NOTICES.txt'),
        (Join-Path $extensionSource 'manifest.json'),
        (Join-Path $PSScriptRoot '..\..\LICENSE')
    )) {
        if (-not (Test-Path -LiteralPath $required -PathType Leaf)) {
            throw "Required preview package file is missing: $required"
        }
    }

    New-Item -ItemType Directory -Path $app -Force | Out-Null
    Copy-Item -LiteralPath (Join-Path $release 'localscribe-desktop.exe') -Destination $app
    Copy-Item -LiteralPath (Join-Path $release 'localscribe-speaker-helper.exe') -Destination $app
    Copy-Item -LiteralPath (Join-Path $release 'localscribe-browser-host.exe') -Destination $app
    Copy-Item -LiteralPath (Join-Path $release 'localscribe-mcp.exe') -Destination $app
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot '..\..\LICENSE') -Destination (Join-Path $app 'LICENSE')
    New-Item -ItemType Directory -Path (Join-Path $app 'runtimes\whisper\cpu') -Force | Out-Null
    Copy-Item -Path (Join-Path $cpuRuntimeSource '*') -Destination (Join-Path $app 'runtimes\whisper\cpu') -Recurse
    New-Item -ItemType Directory -Path (Join-Path $app 'runtimes\whisper\vulkan') -Force | Out-Null
    Copy-Item -Path (Join-Path $runtimeSource '*') -Destination (Join-Path $app 'runtimes\whisper\vulkan') -Recurse
    $speakerDestination = Join-Path $app 'runtimes\speakers'
    New-Item -ItemType Directory -Path $speakerDestination -Force | Out-Null
    Copy-Item -Path (Join-Path $speakersSource '*') -Destination $speakerDestination -Recurse
    $extensionDestination = Join-Path $app 'browser\chrome'
    New-Item -ItemType Directory -Path $extensionDestination -Force | Out-Null
    Get-ChildItem -LiteralPath $extensionSource -Force | Copy-Item -Destination $extensionDestination -Recurse

    $outputDirectory = Split-Path -Parent $output
    New-Item -ItemType Directory -Path $outputDirectory -Force | Out-Null
    Add-Type -AssemblyName System.IO.Compression
    $stagedZip = Join-Path $root 'preview.zip'
    $zipStream = [IO.File]::Create($stagedZip)
    try {
        $archive = [IO.Compression.ZipArchive]::new($zipStream, [IO.Compression.ZipArchiveMode]::Create, $true)
        try {
            foreach ($file in Get-ChildItem -LiteralPath $app -File -Recurse) {
                # Windows PowerShell 5's Compress-Archive can write backslashes into ZIP entries.
                $relative = $file.FullName.Substring($root.Length + 1).Replace('\', '/')
                $entry = $archive.CreateEntry($relative, [IO.Compression.CompressionLevel]::Optimal)
                $target = $entry.Open()
                try {
                    $source = [IO.File]::OpenRead($file.FullName)
                    try { $source.CopyTo($target) } finally { $source.Dispose() }
                } finally { $target.Dispose() }
            }
        } finally { $archive.Dispose() }
    } finally { $zipStream.Dispose() }
    Move-Item -LiteralPath $stagedZip -Destination $output -Force

    if (-not [string]::IsNullOrWhiteSpace($VpkOutputDirectory)) {
        $vpkOutput = [IO.Path]::GetFullPath($VpkOutputDirectory)
        New-Item -ItemType Directory -Path $vpkOutput -Force | Out-Null
        $vpkArgs = @(
            'pack',
            '--packId', 'LocalScribeRust',
            '--packTitle', 'Sonafolio',
            '--packAuthors', 'LocalScribe',
            '--packVersion', $ReleaseVersion,
            '--packDir', $app,
            '--mainExe', 'localscribe-desktop.exe',
            '--runtime', $runtime,
            '--channel', $channel,
            '--outputDir', $vpkOutput,
            '--skipVeloAppCheck'
        )
        if (-not [string]::IsNullOrWhiteSpace($SignParams)) {
            $vpkArgs += @('--signParams', $SignParams)
        } elseif (-not [string]::IsNullOrWhiteSpace($env:LOCALSCRIBE_VPK_SIGN_PARAMS)) {
            $vpkArgs += @('--signParams', $env:LOCALSCRIBE_VPK_SIGN_PARAMS)
        }

        Push-Location (Join-Path $PSScriptRoot '..\..')
        try {
            & dotnet tool run vpk --allow-roll-forward @vpkArgs
        }
        finally {
            Pop-Location
        }
        if ($LASTEXITCODE -ne 0) {
            throw "Velopack packaging failed with exit code $LASTEXITCODE"
        }
    }

    Write-Output $output
}
finally {
    if (Test-Path -LiteralPath $root) {
        Remove-Item -LiteralPath $root -Recurse -Force
    }
}
