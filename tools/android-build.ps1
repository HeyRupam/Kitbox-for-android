# Build the Android app, install it, without needing Developer Mode.
#
#   .\tools\android-build.ps1                    x86_64 debug, for the emulator
#   .\tools\android-build.ps1 -Abi arm64         a real phone
#   .\tools\android-build.ps1 -Release -Install
#
# Why this exists rather than `tauri android build`:
#
# 1. After cargo produces libkitbox_lib.so, the Tauri CLI SYMLINKS it into
#    gen/android/app/src/main/jniLibs/<abi>/. On Windows, creating a symlink
#    needs either an elevated process or Developer Mode, so the build stops
#    with "Creation symbolic link is not allowed for this system". Copying the
#    file does the same job and asks nothing of the machine. This is specific
#    to Tauri: ordinary Android projects have no Rust to place, and Gradle
#    copies rather than links.
#
# 2. Gradle's own rustBuild<Abi><Config> tasks shell out to
#    "C:\Program Files\nodejs\node.bat", which does not exist - node ships
#    node.exe. Those tasks are excluded here and cargo is run directly
#    instead, which is what they were going to do anyway.
#
# Both are Tauri bugs on Windows rather than anything wrong with this project.
# If they are fixed upstream, this script becomes a thin convenience and can
# go away.

param(
    [ValidateSet("x86_64", "arm64", "arm", "x86")]
    [string]$Abi = "x86_64",
    [switch]$Release,
    [switch]$Install
)

$root = Split-Path $PSScriptRoot -Parent
. "$PSScriptRoot\android-env.ps1"

# Gradle, cargo and the jniLibs folder each name the ABIs differently.
$triple = @{ "x86_64" = "x86_64-linux-android"; "arm64" = "aarch64-linux-android";
             "arm" = "armv7-linux-androideabi"; "x86" = "i686-linux-android" }[$Abi]
$jniDir  = @{ "x86_64" = "x86_64"; "arm64" = "arm64-v8a"; "arm" = "armeabi-v7a"; "x86" = "x86" }[$Abi]
$gradleAbi = @{ "x86_64" = "X86_64"; "arm64" = "Arm64"; "arm" = "Arm"; "x86" = "X86" }[$Abi]

$profile = if ($Release) { "release" } else { "debug" }
$config  = if ($Release) { "Release" } else { "Debug" }

Write-Host "`n== 1/5  interface =="
# Not optional, and not an optimisation. `tauri android build` runs this as
# its beforeBuildCommand; driving gradle directly skips it, and then the APK
# carries whatever ui/dist happened to hold. A stale bundle looks exactly like
# a broken feature, and costs an afternoon to tell apart.
& npm --prefix (Join-Path $root "ui") run build
if ($LASTEXITCODE -ne 0) { throw "the interface did not build" }

Write-Host "`n== 2/5  cargo ($triple, $profile) =="
$cargoArgs = @("build", "-p", "kitbox-android", "--target", $triple)
if ($Release) { $cargoArgs += "--release" }
& cargo @cargoArgs
if ($LASTEXITCODE -ne 0) { throw "cargo failed" }

Write-Host "`n== 3/5  copying the library into jniLibs (not symlinking) =="
$so = Join-Path $root "target\$triple\$profile\libkitbox_lib.so"
$dest = Join-Path $root "apps\android\src-tauri\gen\android\app\src\main\jniLibs\$jniDir"
New-Item -ItemType Directory -Force $dest | Out-Null
Copy-Item $so $dest -Force
$mb = [math]::Round((Get-Item $so).Length / 1MB, 1)
Write-Host "    $mb MB -> $dest"

Write-Host "`n== 4/5  gradle =="
$env:JAVA_HOME = if ($env:JAVA_HOME) { $env:JAVA_HOME } else { "C:\Program Files\Android\Android Studio\jbr" }
Push-Location (Join-Path $root "apps\android\src-tauri\gen\android")
try {
    & .\gradlew.bat "assemble$gradleAbi$config" --no-daemon "-xrustBuild$gradleAbi$config"
    if ($LASTEXITCODE -ne 0) { throw "gradle failed" }
} finally { Pop-Location }

# A release build with no signing key configured is written as
# `app-<abi>-release-unsigned.apk`, not `app-<abi>-release.apk`, so looking
# only for the latter reports a path that does not exist and then hands it to
# adb, which fails saying the file is missing rather than saying it is unsigned.
$outDir = Join-Path $root "apps\android\src-tauri\gen\android\app\build\outputs\apk\$Abi\$profile"
$apk = Join-Path $outDir "app-$Abi-$profile.apk"
$unsigned = $false
if (-not (Test-Path $apk)) {
    $alt = Join-Path $outDir "app-$Abi-$profile-unsigned.apk"
    if (Test-Path $alt) { $apk = $alt; $unsigned = $true }
}
Write-Host "`n== 5/5  $apk"
if (Test-Path $apk) { Write-Host "    $([math]::Round((Get-Item $apk).Length / 1MB, 1)) MB" }

if ($Install -and $unsigned) {
    # Android installs nothing without a signature, so stop here and say so
    # rather than letting adb report it as a parsing failure.
    Write-Host ""
    Write-Host "    Not installed: this APK is unsigned." -ForegroundColor Yellow
    Write-Host "    Put a keystore.properties beside gradlew to sign releases;"
    Write-Host "    the README says how. To try this one on a device now:"
    Write-Host ""
    Write-Host "      zipalign -p -f 4 <apk> aligned.apk"
    Write-Host "      apksigner sign --ks `$env:USERPROFILE\.android\debug.keystore ``"
    Write-Host "               --ks-pass pass:android --ks-key-alias androiddebugkey ``"
    Write-Host "               --key-pass pass:android --out signed.apk aligned.apk"
    Write-Host ""
} elseif ($Install) {
    $adb = "$env:ANDROID_HOME\platform-tools\adb.exe"
    & $adb install -r $apk
    & $adb shell am force-stop com.kitbox.android
    & $adb shell am start -n com.kitbox.android/.MainActivity
    Write-Host "`nLogs:  adb logcat -s RustStdoutStderr"
}
