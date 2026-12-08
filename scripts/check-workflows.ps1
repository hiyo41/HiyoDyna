$ErrorActionPreference = "Stop"

$root = Split-Path -Parent $PSScriptRoot
$workflowDir = Join-Path $root ".github\workflows"
$script:checks = 0
$script:failures = @()

function Check([string]$Name, [bool]$Condition) {
    $script:checks++
    if (-not $Condition) {
        $script:failures += $Name
    }
}

function Read-Lines([string]$Path) {
    return @(Get-Content -LiteralPath $Path)
}

function Get-Jobs([string[]]$Lines) {
    $jobs = @()
    $inJobs = $false
    $current = $null
    foreach ($line in $Lines) {
        if ($line -eq "jobs:") {
            $inJobs = $true
            continue
        }
        if (-not $inJobs) { continue }
        if ($line -match "^  ([A-Za-z0-9_-]+):\s*$") {
            if ($current) { $jobs += $current }
            $current = [pscustomobject]@{ Name = $Matches[1]; Lines = @() }
            continue
        }
        if ($line -match "^\S") {
            if ($current) { $jobs += $current }
            break
        }
        if ($current) { $current.Lines += $line }
    }
    if ($current -and ($jobs.Count -eq 0 -or $jobs[-1] -ne $current)) { $jobs += $current }
    return @($jobs)
}

function Get-Needs([pscustomobject]$Job) {
    if (-not $Job) { return @() }
    foreach ($line in $Job.Lines) {
        if ($line -match "^    needs:\s*([A-Za-z0-9_-]+)\s*$") {
            return @($Matches[1])
        }
        if ($line -match "^    needs:\s*\[([^]]+)\]") {
            return @($Matches[1].Split(",") | ForEach-Object { $_.Trim() })
        }
    }
    return @()
}

$workflows = @{}
foreach ($path in Get-ChildItem -LiteralPath $workflowDir -Filter "*.yml") {
    $lines = Read-Lines $path.FullName
    $workflows[$path.Name] = $lines

    for ($index = 0; $index -lt $lines.Count; $index++) {
        if ($lines[$index] -match "^\s*uses:\s*([^\s#]+)") {
            $action = $Matches[1]
            Check "$($path.Name) pins $action to a full commit" (
                $action.StartsWith("./") -or $action -match "^[^/@]+/[^/@]+@[0-9a-f]{40}$"
            )
        }
    }

    $inWorkflowPermissions = $false
    foreach ($line in $lines) {
        if ($line -eq "permissions:") {
            $inWorkflowPermissions = $true
            continue
        }
        if ($inWorkflowPermissions -and $line -match "^\S") {
            $inWorkflowPermissions = $false
        }
        if ($inWorkflowPermissions) {
            Check "$($path.Name) has no workflow-level write permission" ($line -notmatch ":\s*write\s*$")
        }
    }

    foreach ($job in Get-Jobs $lines) {
        $inPermissions = $false
        foreach ($line in $job.Lines) {
            if ($line -eq "    permissions:") {
                $inPermissions = $true
                continue
            }
            if ($inPermissions -and $line -match "^    \S") {
                $inPermissions = $false
            }
            if ($inPermissions -and $line -match "^      [a-z-]+:\s*write\s*$") {
                Check "$($path.Name) job $($job.Name) is allowed to write" ($job.Name -in @("publish", "deploy"))
            }
        }
    }
}

$releaseJobs = Get-Jobs $workflows["release.yml"]
$pagesJobs = Get-Jobs $workflows["pages.yml"]
$ci = $releaseJobs | Where-Object Name -eq "ci"
$build = $releaseJobs | Where-Object Name -eq "build"
$publish = $releaseJobs | Where-Object Name -eq "publish"
$deploy = $pagesJobs | Where-Object Name -eq "deploy"

Check "CI can be reused by the release workflow" (@($workflows["ci.yml"] | Where-Object { $_ -eq "  workflow_call:" }).Count -eq 1)
Check "release runs the same-SHA reusable CI workflow" (
    $ci -and @($ci.Lines | Where-Object { $_ -eq "    uses: ./.github/workflows/ci.yml" }).Count -eq 1 -and
    @($ci.Lines | Where-Object { $_ -match "^\s+ref:" }).Count -eq 0
)
Check "release build needs CI" ($build -and (Get-Needs $build) -contains "ci")
Check "publication needs the release build" ($publish -and (Get-Needs $publish) -contains "build")
Check "Pages deployment needs its tested build" ($deploy -and (Get-Needs $deploy) -contains "build")

# Simulate GitHub's default success() needs chain with a failed CI test job.
$ciFailed = $null -ne $ci
$buildSkipped = $ciFailed -and $build -and (Get-Needs $build) -contains "ci"
$publishSkipped = $buildSkipped -and $publish -and (Get-Needs $publish) -contains "build" -and
    @($publish.Lines | Where-Object { $_ -match "^    if:.*always\(" }).Count -eq 0
Check "a failing CI test simulates a skipped publication" $publishSkipped
Check "publication targets the checked workflow SHA" (
    @($workflows["release.yml"] | Where-Object { $_ -match "gh release create.*--target\s+\`$env:GITHUB_SHA" }).Count -ge 1
)
Check "publish checks out the repository before running gh" (
    @($publish.Lines | Where-Object { $_ -match "uses:\s*actions/checkout@" }).Count -eq 1
)

$cargoCommands = @($workflows["ci.yml"]) + @($workflows["release.yml"]) + @(Read-Lines (Join-Path $PSScriptRoot "check.ps1"))
$cargoCommands = @($cargoCommands | Where-Object { $_ -match "cargo\s+(clippy|test|build)(?:\s|$)" })
foreach ($command in $cargoCommands) {
    Check "Cargo dependency resolution is locked: $($command.Trim())" ($command -match "cargo\s+(clippy|test|build)\s+.*--locked")
}

$dependabot = Get-Content -LiteralPath (Join-Path $root ".github\dependabot.yml") -Raw
Check "Dependabot covers site npm packages" (
    $dependabot -match "package-ecosystem:\s*npm" -and $dependabot -match 'directory:\s*["'']?/site["'']?'
)

$tempRoot = Join-Path $PSScriptRoot ".check-workflows-$PID"
New-Item -ItemType Directory -Force -Path $tempRoot | Out-Null
try {
    $changelogEvents = Join-Path $tempRoot "changelog-events.txt"
    $changelogOutput = Join-Path $tempRoot "release-notes.md"
    $oldRepository = $env:GITHUB_REPOSITORY
    & {
        $env:GITHUB_REPOSITORY = "example/repo"
        function gh {
            [CmdletBinding()]
            param([Parameter(ValueFromRemainingArguments = $true)]$Arguments)
            $command = $Arguments -join " "
            Add-Content -LiteralPath $changelogEvents -Value "gh $command"
            $global:LASTEXITCODE = 0
            if ($command -eq "api repos/example/repo/releases/latest") {
                return '{"tag_name":"v0.0.1-9","prerelease":false,"draft":false}'
            }
            if ($command -match "releases\?per_page=100") {
                $releases = @(1..105 | ForEach-Object {
                    @{ tag_name = "pre-$_"; prerelease = $true; draft = $false }
                })
                $releases += @{ tag_name = "v0.0.1-9"; prerelease = $false; draft = $false }
                return ($releases | ConvertTo-Json -Depth 3)
            }
            throw "Unexpected read-only gh command: $command"
        }
        function git {
            [CmdletBinding()]
            param([Parameter(ValueFromRemainingArguments = $true)]$Arguments)
            Add-Content -LiteralPath $changelogEvents -Value "git $($Arguments -join ' ')"
            $global:LASTEXITCODE = 0
            return "abc1234`tfeat: tested changelog range"
        }

        $script:changelogRan = $false
        try {
            & (Join-Path $PSScriptRoot "changelog.ps1") -FromLatestOfficial -ToTag HEAD `
                -CompareTag "v0.0.1-10" -Output $changelogOutput
            $script:changelogRan = $true
        } catch {
            $script:changelogError = $_.Exception.Message
        }
    }
    $env:GITHUB_REPOSITORY = $oldRepository

    $events = if (Test-Path -LiteralPath $changelogEvents) { Get-Content -LiteralPath $changelogEvents -Raw } else { "" }
    $notes = if (Test-Path -LiteralPath $changelogOutput) { Get-Content -LiteralPath $changelogOutput -Raw } else { "" }
    Check "changelog finds the latest official release beyond 100 prereleases" (
        $script:changelogRan -and $events -match "gh api repos/example/repo/releases/latest" -and
        $events -match "git log v0\.0\.1-9\.\.HEAD" -and $notes -match "tested changelog range"
    )

    $setupRoot = Join-Path $tempRoot "setup"
    $setupBin = Join-Path $setupRoot "bin"
    $setupSource = Join-Path $setupRoot "source"
    $setupLocal = Join-Path $setupRoot "local"
    $setupEvents = Join-Path $tempRoot "setup-events.txt"
    New-Item -ItemType Directory -Force -Path $setupBin, $setupSource, $setupLocal | Out-Null
    @("@echo off", "echo cargo>>`"%SETUP_EVENTS%`"", "exit /b 1") |
        Set-Content -LiteralPath (Join-Path $setupBin "cargo.cmd") -Encoding ASCII
    $oldPath = $env:PATH
    $oldLocal = $env:LOCALAPPDATA
    $oldEvents = $env:SETUP_EVENTS
    & {
        $env:PATH = "$setupBin;$env:PATH"
        $env:LOCALAPPDATA = $setupLocal
        $env:SETUP_EVENTS = $setupEvents
        $script:setupProcessReads = 0
        function Get-CimInstance {
            [CmdletBinding()]
            param([Parameter(Position = 0)][string]$ClassName, [string]$Filter)
        }
        function Get-Process {
            [CmdletBinding()]
            param([Parameter(Position = 0)][string[]]$Name)
            $script:setupProcessReads++
            if ($script:setupProcessReads -gt 1) { return }
            $close = [scriptblock]::Create("Add-Content -LiteralPath '$setupEvents' -Value 'CloseMainWindow'; `$true")
            $process = [pscustomobject]@{}
            $process | Add-Member -MemberType ScriptMethod -Name CloseMainWindow -Value $close
            return $process
        }
        function Stop-Process {
            [CmdletBinding()]
            param([int]$Id, [switch]$Force, [Parameter(ValueFromPipeline = $true)]$InputObject)
            process { Add-Content -LiteralPath $setupEvents -Value "Stop-Process" }
        }
        function Start-Sleep {
            [CmdletBinding()]
            param([int]$Milliseconds)
        }
        function Remove-Item {
            [CmdletBinding()]
            param([string]$LiteralPath, [string]$Path, [switch]$Force, [switch]$Recurse)
        }

        $script:setupFailed = $false
        try {
            & (Join-Path $PSScriptRoot "setup.ps1") -RepoPath $setupSource -NoAutostart
        } catch {
            $script:setupFailed = $true
        }
    }
    $env:PATH = $oldPath
    $env:LOCALAPPDATA = $oldLocal
    $env:SETUP_EVENTS = $oldEvents

    $setupEventText = if (Test-Path -LiteralPath $setupEvents) { Get-Content -LiteralPath $setupEvents -Raw } else { "" }
    Check "a failed Cargo build never closes the installed app" (
        $script:setupFailed -and $setupEventText -match "cargo" -and $setupEventText -notmatch "CloseMainWindow|Stop-Process"
    )
} finally {
    if ($oldRepository) { $env:GITHUB_REPOSITORY = $oldRepository } else { Remove-Item Env:GITHUB_REPOSITORY -ErrorAction SilentlyContinue }
    if ($oldPath) { $env:PATH = $oldPath }
    if ($oldLocal) { $env:LOCALAPPDATA = $oldLocal } else { Remove-Item Env:LOCALAPPDATA -ErrorAction SilentlyContinue }
    if ($oldEvents) { $env:SETUP_EVENTS = $oldEvents } else { Remove-Item Env:SETUP_EVENTS -ErrorAction SilentlyContinue }
    Remove-Item -LiteralPath $tempRoot -Recurse -Force -ErrorAction SilentlyContinue
}

if ($script:failures.Count -gt 0) {
    Write-Error "Workflow checks failed ($($script:failures.Count)/$($script:checks)):`n$($script:failures | ForEach-Object { "- $_" } | Out-String)"
    exit 1
}

Write-Output "Workflow checks passed ($($script:checks) checks)."
exit 0
