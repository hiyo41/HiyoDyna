param(
    [string]$FromTag = "",
    [string]$ToTag = "HEAD",
    [string]$CompareTag = "",
    [string]$Output = "release-notes.md",
    [switch]$FromLatestOfficial
)

$ErrorActionPreference = "Stop"
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false)

$repo = if ($env:GITHUB_REPOSITORY) { $env:GITHUB_REPOSITORY } else { "hiyo41/HiyoDyna" }
if ($FromLatestOfficial -and $FromTag) {
    throw "FromTag and FromLatestOfficial cannot be used together."
}
if ($FromLatestOfficial) {
    $latestResponse = gh api "repos/$repo/releases/latest" 2>&1
    if ($LASTEXITCODE -eq 0) {
        $latest = $latestResponse | ConvertFrom-Json
        if (-not $latest.tag_name) {
            throw "The latest official release response did not include a tag."
        }
        $FromTag = [string]$latest.tag_name
    } else {
        $message = $latestResponse | Out-String
        if ($message -notmatch '\b404\b') {
            throw "Could not resolve the latest official release: $message"
        }
    }
}
foreach ($ref in @($FromTag, $ToTag, $CompareTag)) {
    if ($ref -and $ref -notmatch '^[A-Za-z0-9._/-]+$') {
        throw "Invalid git ref: $ref"
    }
}
$range = if ($FromTag) { "$FromTag..$ToTag" } else { $ToTag }

$raw = git log $range --no-merges --pretty=format:"%h%x09%s"
if ($LASTEXITCODE -ne 0) {
    throw "git log failed for range $range"
}

$commits = @()
foreach ($line in ($raw -split "`n")) {
    if (-not $line.Trim()) { continue }
    $parts = $line -split "`t", 2
    if ($parts.Count -ne 2) { continue }
    $commits += [pscustomobject]@{
        Sha = $parts[0]
        Subject = $parts[1]
    }
}

$groups = [ordered]@{
    "Features" = @()
    "Bug Fixes" = @()
    "Performance" = @()
    "Documentation" = @()
    "Build and CI" = @()
    "Other Changes" = @()
}

$categories = @{
    "feat" = "Features"
    "fix" = "Bug Fixes"
    "perf" = "Performance"
    "docs" = "Documentation"
    "build" = "Build and CI"
    "ci" = "Build and CI"
    "chore" = "Build and CI"
}

foreach ($commit in $commits) {
    $category = "Other Changes"
    $description = $commit.Subject
    if ($description -match '^(?<type>[a-zA-Z]+)(\([^)]*\))?!?:\s*(?<desc>.+)$') {
        $type = $Matches["type"].ToLowerInvariant()
        $description = $Matches["desc"]
        if ($categories.ContainsKey($type)) {
            $category = $categories[$type]
        }
    }
    $groups[$category] += "- $description ([$($commit.Sha)](https://github.com/$repo/commit/$($commit.Sha)))"
}

$lines = @("# What's Changed", "")
if ($commits.Count -eq 0) {
    $lines += "No changes since the previous release."
} else {
    foreach ($name in $groups.Keys) {
        if ($groups[$name].Count -gt 0) {
            $lines += "## $name"
            $lines += $groups[$name]
            $lines += ""
        }
    }
    if ($FromTag) {
        $linkTag = if ($CompareTag) { $CompareTag } else { $ToTag }
        $lines += "**Full Changelog**: https://github.com/$repo/compare/$FromTag...$linkTag"
    }
}

$path = [System.IO.Path]::GetFullPath($Output)
$utf8 = New-Object System.Text.UTF8Encoding($false)
[System.IO.File]::WriteAllLines($path, $lines, $utf8)
