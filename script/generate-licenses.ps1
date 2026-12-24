$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
. "$PSScriptRoot/lib/timeout.ps1"

$CARGO_ABOUT_VERSION="0.8.2"
$outputFile=$args[0] ? $args[0] : "$(Get-Location)/assets/licenses.md"
$templateFile="script/licenses/template.md.hbs"

$needsInstall = $false
try {
    $versionOutput = cargo about --version
    if (-not ($versionOutput -match "cargo-about $CARGO_ABOUT_VERSION")) {
        $needsInstall = $true
    } else {
        Write-Host "cargo-about@$CARGO_ABOUT_VERSION is already installed"
    }
} catch {
    $needsInstall = $true
}

if ($needsInstall) {
    Write-Host "Installing cargo-about@$CARGO_ABOUT_VERSION..."
    cargo install "cargo-about@$CARGO_ABOUT_VERSION"
}

Write-Host "Generating cargo licenses"

$licensesTimeoutSeconds = if ($env:LICENSES_TIMEOUT_SECONDS) { [int]$env:LICENSES_TIMEOUT_SECONDS } else { 1200 }
# Match the Unix default: missing dependency licenses fail the build unless
# a developer explicitly requests a non-distributable, incomplete report.
$failFlag = if ([string]::IsNullOrEmpty($env:ALLOW_MISSING_LICENSES)) { "--fail" } else { "" }
$cargoLicenseFile = [System.IO.Path]::GetTempFileName()
try {
    $licenseArgs = @('about', 'generate', '--locked', '--workspace', $failFlag, '-c', 'script/licenses/zed-licenses.toml', $templateFile, '-o', $cargoLicenseFile) | Where-Object { $_ }
    Invoke-WithTimeout -Command (@('cargo') + $licenseArgs) -TimeoutSeconds $licensesTimeoutSeconds -TimeoutMessage "licenses generation stalled; see the cargo about output above (killed after ${licensesTimeoutSeconds}s)"
    node "$PSScriptRoot/licenses/assemble-notices.js" $cargoLicenseFile $outputFile
} finally {
    Remove-Item -LiteralPath $cargoLicenseFile -Force
}

Write-Host "generate-licenses completed. See $outputFile"
