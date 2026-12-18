# Build both architecture packages on the same Windows SDK and validate their bundle.
param(
    [Parameter(Mandatory)] [string] $InputDirectory,
    [Parameter(Mandatory)] [string] $OutputDirectory,
    [Parameter(Mandatory)] [string] $Version,
    [Parameter(Mandatory)] [string] $Publisher
)
$ErrorActionPreference = 'Stop'
if ($Version -notmatch '^\d+\.\d+\.\d+$' -or $Publisher -notmatch '^CN=') {
    throw 'Expected a three-part version and the certificate subject beginning with CN=.'
}
$publisherXml = [Security.SecurityElement]::Escape($Publisher)
$tool = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\makeappx.exe" |
    Sort-Object { [version]$_.Directory.Parent.Name } -Descending | Select-Object -First 1
if (!$tool) { throw 'Windows SDK MakeAppx.exe is required.' }
$work = Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid().ToString())
$packages = New-Item -ItemType Directory -Path "$work/packages" -Force
$bundle = Join-Path (New-Item -ItemType Directory -Force $OutputDirectory).FullName 'Sonafolio-Windows.msixbundle'
Add-Type -AssemblyName System.Drawing
$icon = [Drawing.Image]::FromFile((Resolve-Path "$PSScriptRoot/../../assets/brand/mark-1024.png").Path)
try {
    foreach ($arch in 'x64','arm64') {
        $zip = @(Get-ChildItem -LiteralPath $InputDirectory -Recurse -Filter "Sonafolio-Preview-windows-$arch.zip")
        if ($zip.Count -ne 1) { throw "Expected one $arch input" }
        Expand-Archive -LiteralPath $zip[0].FullName -DestinationPath "$work/$arch"
        $app = "$work/$arch/Sonafolio"
        $exe = [IO.File]::ReadAllBytes("$app/sonafolio-desktop.exe")
        $machine = [BitConverter]::ToUInt16($exe, [BitConverter]::ToInt32($exe, 60) + 4)
        if ($machine -ne @{x64=0x8664;arm64=0xaa64}[$arch]) { throw "Wrong executable for $arch" }
        foreach ($size in 44,50,150) {
            $bitmap = [Drawing.Bitmap]::new($icon, $size, $size)
            try { $bitmap.Save("$app/Logo$size.png", [Drawing.Imaging.ImageFormat]::Png) }
            finally { $bitmap.Dispose() }
        }
        @"
<?xml version="1.0" encoding="utf-8"?>
<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10"
 xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10"
 xmlns:desktop6="http://schemas.microsoft.com/appx/manifest/desktop/windows10/6"
 xmlns:rescap="http://schemas.microsoft.com/appx/manifest/foundation/windows10/restrictedcapabilities"
 IgnorableNamespaces="uap desktop6 rescap">
 <Identity Name="Sonafolio.Desktop" Publisher="$publisherXml" Version="$Version.0" ProcessorArchitecture="$arch"/>
 <Properties>
  <DisplayName>Sonafolio</DisplayName><PublisherDisplayName>Sonafolio</PublisherDisplayName>
  <Logo>Logo50.png</Logo>
  <desktop6:RegistryWriteVirtualization>disabled</desktop6:RegistryWriteVirtualization>
  <desktop6:FileSystemWriteVirtualization>disabled</desktop6:FileSystemWriteVirtualization>
 </Properties>
 <Dependencies><TargetDeviceFamily Name="Windows.Desktop" MinVersion="10.0.22000.0" MaxVersionTested="10.0.26100.0"/></Dependencies>
 <Resources><Resource Language="en-US"/><Resource Language="fr-FR"/></Resources>
 <Applications><Application Id="Sonafolio" Executable="sonafolio-desktop.exe" EntryPoint="Windows.FullTrustApplication">
  <uap:VisualElements DisplayName="Sonafolio" Description="Meeting notes and recordings" BackgroundColor="transparent"
    Square150x150Logo="Logo150.png" Square44x44Logo="Logo44.png"/>
 </Application></Applications>
 <Capabilities>
  <rescap:Capability Name="runFullTrust"/>
  <rescap:Capability Name="unvirtualizedResources"/>
  <DeviceCapability Name="microphone"/>
 </Capabilities>
</Package>
"@ | Set-Content -LiteralPath "$app/AppxManifest.xml" -Encoding utf8
        & $tool.FullName pack /o /d $app /p "$packages/Sonafolio-$arch.msix"
        if ($LASTEXITCODE) { throw "MakeAppx failed for $arch" }
    }
    & $tool.FullName bundle /o /bv "$Version.0" /d $packages.FullName /p $bundle
    if ($LASTEXITCODE) { throw 'MakeAppx bundle failed' }
    & $tool.FullName unbundle /o /p $bundle /d "$work/check"
    if ($LASTEXITCODE) { throw 'MakeAppx unbundle failed' }
    foreach ($file in Get-ChildItem $packages.FullName -Filter '*.msix') {
        if ((Get-FileHash $file.FullName).Hash -ne (Get-FileHash "$work/check/$($file.Name)").Hash) {
            throw "Bundled file changed: $($file.Name)"
        }
    }
} finally {
    $icon.Dispose()
    Remove-Item -LiteralPath $work -Recurse -Force
}
