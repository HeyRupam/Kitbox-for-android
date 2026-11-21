# Point cargo and the `cc` crate at the NDK, for this shell only.
#
# Dot-source it:  . .\tools\android-env.ps1
#
# Nothing here is written to the machine or committed as an absolute path: the
# NDK location comes from $env:NDK_HOME (or ANDROID_HOME\ndk if exactly one
# version is installed), so this works elsewhere without editing.
#
# Why env vars rather than .cargo/config.toml: the linker is an absolute path
# that differs per machine, and a committed config file would either hardcode
# one laptop or need a template step. Cargo reads CARGO_TARGET_<TRIPLE>_LINKER,
# so there is nothing to commit but this script.
#
# ASCII only, deliberately. Windows PowerShell 5.1 reads .ps1 as the system
# ANSI codepage unless the file has a BOM, so a smart quote or a dash in a
# comment becomes mojibake and the parser dies on it. Worse, when this script
# is dot-sourced on a one-line chain, the throw stops the script but the next
# command still runs, so the build proceeds with none of these set and the
# error you get is from cc-rs, three screens away from the cause. Keep it plain.

# No $ErrorActionPreference here on purpose. This script is dot-sourced, so
# setting it would leave it set in the caller's shell, and then the first line
# cargo writes to stderr becomes a terminating error and the build dies on its
# own progress output. The throws below are terminating regardless.

# The lowest Android this app supports. Must match minSdk in build.gradle.kts:
# the NDK ships one clang wrapper per API level, and linking against a newer
# one than minSdk yields a binary that will not load on a device at minSdk.
$ApiLevel = 29

if (-not $env:NDK_HOME) {
    $sdk = if ($env:ANDROID_HOME) { $env:ANDROID_HOME } else { "$env:LOCALAPPDATA\Android\Sdk" }
    $found = @(Get-ChildItem "$sdk\ndk" -Directory -ErrorAction SilentlyContinue)
    if ($found.Count -eq 1) {
        $env:NDK_HOME = $found[0].FullName
        Write-Host "NDK_HOME was unset; using the only one installed: $($found[0].Name)"
    } elseif ($found.Count -gt 1) {
        throw "Several NDKs installed ($($found.Name -join ', ')). Set NDK_HOME to the one you want."
    } else {
        throw "No NDK under $sdk\ndk. Install one in Android Studio, or set NDK_HOME."
    }
}

$bin = "$env:NDK_HOME\toolchains\llvm\prebuilt\windows-x86_64\bin"
if (-not (Test-Path $bin)) { throw "Not an NDK for this host: $bin does not exist." }

# aarch64 is every real phone since 2015. x86_64 is what the emulators here
# run, so it is not optional if you want to test without a cable.
$triples = @("aarch64-linux-android", "x86_64-linux-android")

foreach ($triple in $triples) {
    $clang = Join-Path $bin "$triple$ApiLevel-clang.cmd"
    $clangxx = Join-Path $bin "$triple$ApiLevel-clang++.cmd"
    if (-not (Test-Path $clang)) { throw "Missing $clang. Does this NDK support API $ApiLevel ?" }

    # cc-rs looks up CC_<triple> with the hyphens intact, and cargo wants the
    # triple upper-cased with hyphens turned into underscores. They disagree,
    # so both spellings are set from the one source.
    $cargoVar = "CARGO_TARGET_" + $triple.ToUpper().Replace("-", "_") + "_LINKER"

    [Environment]::SetEnvironmentVariable($cargoVar, $clang, "Process")
    [Environment]::SetEnvironmentVariable("CC_$triple", $clang, "Process")
    [Environment]::SetEnvironmentVariable("CXX_$triple", $clangxx, "Process")
    [Environment]::SetEnvironmentVariable("AR_$triple", (Join-Path $bin "llvm-ar.exe"), "Process")
}

Write-Host "NDK   $env:NDK_HOME"
Write-Host "API   $ApiLevel"
Write-Host "Ready $($triples -join ', ')"
