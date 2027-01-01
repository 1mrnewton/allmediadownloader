# Makes the installer for Windows, an .msi, from a release build:
#
#     powershell -ExecutionPolicy Bypass -File packaging\windows\package.ps1
#
# Everything goes to target\package, and nothing is installed. README.md, in
# the folder of this script, says what has to be there first.
#
# NOT TRIED. It was written on a Mac, for the PowerShell 5.1 that comes with
# Windows. Its first run is step 4 of README.md.
#
# Only plain letters in here: PowerShell 5.1 does not read this file as UTF-8.

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# Every failure ends here, in one sentence that says what to do.
trap {
    [Console]::Error.WriteLine("package: $($_.Exception.Message)")
    exit 1
}

##############################################################################
# WHAT A RELEASE SETS

# THE OWNER'S SIGNATURE GOES HERE, or into the environment as SIGN_COMMAND: a
# program or a script that signs, in its place, the file whose path it is
# given. Without one nothing is signed, and Windows warns whoever downloads
# the installer.
$SignCommand = ''

# What Windows may offer the app for: the names of files in opens\, with
# spaces between them, here or in the environment as OPENS. The user chooses
# which app opens a link or a file; this only puts the app on the list. 'none'
# keeps it off, because Windows has no variable with nothing in it.
$Opens = 'magnet torrent allmedia'

# Versions of WiX differ in what they take. README.md says why this one.
$WixVersion = '7.0.1'
##############################################################################

if ($env:SIGN_COMMAND) { $SignCommand = $env:SIGN_COMMAND }
if ($env:OPENS) { $Opens = $env:OPENS }

$Triple = 'x86_64-pc-windows-msvc'
$Programs = @('allmedia', 'allmedia-native-host')
# What the .wxs files take, the last one with all that is in it. test.py checks
# that they name these and no others.
$Installed = @(
    'allmedia.exe'
    'allmedia-native-host.exe'
    'Licences.txt'
    'AllMedia.ico'
    'browser-extension'
)

function Write-Step([string]$Text) {
    Write-Host ''
    Write-Host $Text
}

# Runs a program, and stops with $Advice if it fails. What it prints on the
# way is not a failure, also where PowerShell 5.1 would take it for one.
function Invoke-Tool([string]$Advice, [scriptblock]$Command) {
    $ErrorActionPreference = 'Continue'
    $global:LASTEXITCODE = 0
    & $Command
    if ($LASTEXITCODE -ne 0) { throw $Advice }
}

# Signs files, if there is something to sign them with.
function Add-Signature([string[]]$Paths) {
    if (-not $SignCommand) { return }
    foreach ($path in $Paths) {
        # NOT TRIED: nobody but the owner can sign.
        Invoke-Tool "$path was not signed; $SignCommand says why" { & $SignCommand $path }
        $signature = Get-AuthenticodeSignature $path
        if ($signature.Status -ne 'Valid') {
            throw "the signature of $path is not valid: $($signature.StatusMessage)"
        }
    }
}

# The machine and its tools, before anything is built.

if ($env:OS -ne 'Windows_NT') { throw 'this makes a Windows installer and needs Windows' }

$tools = [ordered]@{
    cargo = 'install Rust from https://rustup.rs'
    rustc = 'install Rust from https://rustup.rs'
    python = 'install Python 3 from https://www.python.org and have it added to PATH'
    wix = "dotnet tool install --global wix --version $WixVersion"
}
foreach ($tool in $tools.Keys) {
    if (-not (Get-Command $tool -ErrorAction SilentlyContinue)) {
        throw "$tool is missing: $($tools[$tool])"
    }
}

$root = Split-Path (Split-Path $PSScriptRoot)
Set-Location $root

# Windows has a "python" that only opens its store. It fails here as well.
Invoke-Tool "python is missing or older than 3.9: $($tools['python'])" {
    python -c 'import sys; sys.exit(sys.version_info < (3, 9))'
}

$rust = Invoke-Tool 'rustc does not start; the toolchain is the one in rust-toolchain.toml' {
    rustc --version
}
if ($rust -match '-(nightly|beta|dev)') {
    throw "a release needs a stable toolchain, and this is $rust"
}
$libraries = Invoke-Tool "rustc does not know $Triple" {
    rustc --print target-libdir --target $Triple
}
if (-not (Test-Path $libraries)) {
    throw "Rust can't build for $Triple yet: rustup target add $Triple"
}

$wix = Invoke-Tool 'wix does not start; it needs .NET, see step 1 of packaging\windows\README.md' {
    wix --version
}
if ("$wix" -notmatch "^$([regex]::Escape($WixVersion))(\+|$)") {
    throw "this needs WiX $WixVersion and finds ${wix}: dotnet tool update --global wix --version $WixVersion"
}
# Not by way of Invoke-Tool: WiX ends with 2 when it has no extension yet, and
# it writes its errors where its answers go. An extension that is there and
# whole is one line, its name and its version. Before the licence is accepted
# WiX answers nothing but WIX7015, except to --version.
$util = 'WixToolset.Util.wixext'
$answer = @(& {
    $ErrorActionPreference = 'Continue'
    wix extension list --global
})
$ended = $LASTEXITCODE
if ($answer -notcontains "$util $WixVersion") {
    $answer | ForEach-Object { Write-Host $_ }
    if ("$answer" -match 'WIX7015') {
        throw 'the licence of WiX has not been accepted on this computer yet: read it, and accept it as in step 2 of packaging\windows\README.md'
    }
    if ($ended -ne 0 -and $ended -ne 2) {
        throw 'WiX does not say which extensions it has. If the lines above do not help, install it again as in step 2 of packaging\windows\README.md'
    }
    throw "WiX needs its Util extension, whole and in version ${WixVersion}: wix extension add --global $util/$WixVersion"
}

# gpui compiles its shaders with fxc.exe. By itself it only looks for the one
# of a single version of the Windows SDK.
if (-not $env:GPUI_FXC_PATH) {
    $kits = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin'
    $fxc = Get-ChildItem "$kits\10.*\x64\fxc.exe" -ErrorAction SilentlyContinue |
        Sort-Object { [version]$_.Directory.Parent.Name } |
        Select-Object -Last 1
    if (-not $fxc) {
        throw 'fxc.exe is missing: add the Windows SDK in the Visual Studio Installer, or name the file in GPUI_FXC_PATH'
    }
    $env:GPUI_FXC_PATH = $fxc.FullName
}

$work = Join-Path $root 'target\package'
$new = Join-Path $work 'new'
$stage = Join-Path $new 'files'
$sources = Join-Path $new 'sources'
if (Test-Path $new) { Remove-Item $new -Recurse -Force }
New-Item $stage -ItemType Directory -Force | Out-Null

# Before the build, because these are quick and can say no.
Write-Step 'The sources of the installer'
$parts = @($Opens -split '\s+' | Where-Object { $_ -and $_ -ne 'none' })
$version = Invoke-Tool 'the sources of the installer could not be written; the line above says why' {
    python packaging\windows\sources.py $sources @parts
}
Copy-Item packaging\windows\icon\AllMedia.ico $stage
Invoke-Tool 'the browser extension could not be copied; the lines above say why' {
    python packaging\extension.py "$stage\browser-extension"
}

Write-Step 'Licences'
# By way of cmd, because PowerShell 5.1 would write the file as UTF-16.
Invoke-Tool 'a licence is in the way; the lines above name it, and packaging\README.md says what to do' {
    cmd /d /c "python packaging\licences.py --target $Triple allmedia-desktop allmedia-native-host > target\package\new\files\Licences.txt"
}

Write-Step "Building $version for $Triple"
$cargoHome = Join-Path $env:USERPROFILE '.cargo'
if ($env:CARGO_HOME) { $cargoHome = $env:CARGO_HOME }
$sysroot = Invoke-Tool 'rustc does not say where it is' { rustc --print sysroot }
try {
    # Keeps what turns the numbers of a crash report into lines of code, in a
    # .pdb beside each program.
    $env:CARGO_PROFILE_RELEASE_DEBUG = 'line-tables-only'
    # The C runtime goes into the programs: a new Windows does not have it.
    # Paths of this machine, with the name of its user in them, get other
    # names.
    $env:CARGO_ENCODED_RUSTFLAGS = @(
        '-Ctarget-feature=+crt-static'
        "--remap-path-prefix=$root=/allmedia"
        "--remap-path-prefix=$cargoHome=/cargo"
        "--remap-path-prefix=$sysroot=/rust"
    ) -join [char]0x1f
    Invoke-Tool 'the build failed. If it says that link.exe or rc.exe is missing, add "Desktop development with C++" in the Visual Studio Installer' {
        cargo build --release --locked --bins --target $Triple --target-dir target\package\build -p allmedia-desktop -p allmedia-native-host
    }
} finally {
    Remove-Item Env:CARGO_PROFILE_RELEASE_DEBUG, Env:CARGO_ENCODED_RUSTFLAGS -ErrorAction SilentlyContinue
}

Write-Step 'Checking the programs'
$built = Join-Path $work "build\$Triple\release"
foreach ($program in $Programs) {
    Copy-Item "$built\$program.exe" $stage
    # The name of a .pdb has a "_" where that of the program has a "-".
    $symbols = @(Get-ChildItem "$built\*.pdb" | Where-Object { $_.BaseName.Replace('_', '-') -eq $program })
    if (-not $symbols) {
        throw "$program.exe came without its .pdb, and nobody could read its crash reports: look in $built"
    }
    Copy-Item $symbols[0].FullName $new

    # Every byte as one letter, to look for names in it.
    $bytes = [IO.File]::ReadAllBytes("$stage\$program.exe")
    $letters = [Text.Encoding]::GetEncoding(28591).GetString($bytes)
    foreach ($library in 'VCRUNTIME140.dll', 'MSVCP140.dll') {
        if ($letters.IndexOf($library, [StringComparison]::OrdinalIgnoreCase) -ge 0) {
            throw "$program.exe needs $library, which other computers may not have: it was built without crt-static"
        }
    }
    if ($letters.IndexOf("$env:USERPROFILE\", [StringComparison]::OrdinalIgnoreCase) -ge 0) {
        Write-Warning "$program.exe has paths of this machine in it, with the name of its user"
    }
    if (-not (Get-Item "$stage\$program.exe").VersionInfo.ProductVersion) {
        Write-Warning "$program.exe has no version in its properties, which SignPath asks for: see packaging\windows\README.md"
    }
}
Add-Signature ($Programs | ForEach-Object { "$stage\$_.exe" })

Write-Step 'Making the installer'
foreach ($name in $Installed) {
    if (-not (Test-Path "$stage\$name")) { throw "$name is not in $stage, and the installer needs it" }
}
$msi = Join-Path $new "AllMediaDownloader-$version-x64.msi"
$written = @(Get-ChildItem "$sources\*.wxs" | ForEach-Object { $_.FullName })
# With the version: without one WiX takes the highest it has.
Invoke-Tool 'wix did not make the installer; the lines above say what it does not take, and packaging\windows\allmedia.wxs is the place to change' {
    wix build -arch x64 -ext "$util/$WixVersion" -bindpath $stage -pdbtype none -out $msi @written
}
# The rules of Windows Installer (ICE). Warnings pass: ICE91 and ICE61 are
# expected, see README.md.
Invoke-Tool 'the installer breaks a rule of Windows Installer; the lines above name it, and packaging\windows\allmedia.wxs is the place to change' {
    wix msi validate $msi
}
Add-Signature $msi

$out = Join-Path $work "$version-x64"
if (Test-Path $out) { Remove-Item $out -Recurse -Force }
Remove-Item $stage, $sources -Recurse -Force
Move-Item $new $out

Write-Step "Done: $out"
Get-ChildItem $out | ForEach-Object {
    Write-Host ('{0,8:N1} MB  {1}' -f ($_.Length / 1MB), $_.Name)
}
if (-not $SignCommand) { Write-Warning 'the programs and the installer are not signed' }
