$ErrorActionPreference = "Stop"

$revision = "8e8f5cb9ad851aaa33c988c00a6c025e93f5fc39"
$source = "git+https://github.com/microsoft/windows-rs?rev=$revision"
$resolvedSource = "$source#$revision"
$direct = @("windows", "windows-core", "windows-future", "windows-sys")
$typed = @(
    "windows",
    "windows-core",
    "windows-future",
    "windows-collections",
    "windows-numerics",
    "windows-reference",
    "windows-time",
    "windows-implement",
    "windows-interface",
    "windows-result",
    "windows-strings",
    "windows-threading"
)

Push-Location (Join-Path $PSScriptRoot "..")
try {
    $json = cargo metadata --locked --format-version 1
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    $metadata = $json | Out-String | ConvertFrom-Json
    $root = $metadata.packages | Where-Object { $_.id -eq $metadata.resolve.root }
    if ($null -eq $root) { throw "Could not identify the root package" }

    foreach ($name in $direct) {
        $dependency = $root.dependencies | Where-Object { $_.name -eq $name }
        if ($null -eq $dependency) { throw "Missing direct dependency: $name" }
        if ($dependency.source -ne $source) {
            throw "$name must use $source, found $($dependency.source)"
        }
        $package = $metadata.packages | Where-Object {
            $_.name -eq $name -and $_.source -eq $resolvedSource
        }
        if ($null -eq $package) { throw "Missing resolved Git package: $name" }
        if ($package.version -ne "0.101.0") {
            throw "$name must be 0.101.0, found $($package.version)"
        }
    }

    $typedPackages = $metadata.packages | Where-Object { $_.name -in $typed }
    foreach ($package in $typedPackages) {
        if ($package.source -ne $resolvedSource) {
            throw "Typed COM/WinRT package is outside the pinned family: $($package.id)"
        }
    }
    $duplicates = $typedPackages | Group-Object name | Where-Object { $_.Count -ne 1 }
    if ($duplicates) {
        throw "Typed COM/WinRT family is not coherent: $($duplicates.name -join ', ')"
    }

    foreach ($package in $metadata.packages | Where-Object { $_.name -eq "windows-sys" }) {
        $pinned = $package.source -eq $resolvedSource -and $package.version -eq "0.101.0"
        $rawDuplicate = $package.source -eq "registry+https://github.com/rust-lang/crates.io-index" -and
            $package.version -in @("0.52.0", "0.61.2")
        if (-not ($pinned -or $rawDuplicate)) {
            throw "Unexpected windows-sys package: $($package.id)"
        }
    }

    Write-Host "PASS: Windows crates use $revision with one typed COM/WinRT family"
}
finally {
    Pop-Location
}
