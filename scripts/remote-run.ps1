[CmdletBinding()]
param(
    [ValidateSet("test", "clippy", "check", "bench", "unipn-test", "unipn-fuzz", "exec", "sync-only", "sync-status", "sync-pause", "sync-stop")]
    [string]$Scenario = "test",

    [string]$Command = "",

    [string[]]$ExtraArgs = @(),

    [string]$RemoteHost = $(if ($env:CONCIR_REMOTE_HOST) { $env:CONCIR_REMOTE_HOST } else { "kevin@192.168.188.1" }),

    [string]$RemoteDir = $(if ($env:CONCIR_REMOTE_DIR) { $env:CONCIR_REMOTE_DIR } else { "~/concir-remote" }),

    [string]$SessionName = $(if ($env:CONCIR_MUTAGEN_SESSION) { $env:CONCIR_MUTAGEN_SESSION } else { "concir-remote" }),

    [string]$Toolchain = $(if ($env:CONCIR_REMOTE_TOOLCHAIN) { $env:CONCIR_REMOTE_TOOLCHAIN } else { "" }),

    [string]$Pull = "",

    [switch]$NoSync,

    [switch]$DryRun
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

if ($Command -and $Scenario -eq "test") {
    $Scenario = "exec"
}

if ($Scenario -eq "exec" -and [string]::IsNullOrWhiteSpace($Command)) {
    throw "Scenario 'exec' requires a non-empty -Command."
}

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$MutagenExe = (Get-Command mutagen -ErrorAction Stop).Source
$SshExe = (Get-Command ssh -ErrorAction Stop).Source
$ScpExe = (Get-Command scp -ErrorAction Stop).Source
$SshOpts = @("-o", "BatchMode=yes", "-o", "ConnectTimeout=10")

function Invoke-Native([string]$Exe, [string[]]$ArgList) {
    $prev = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    try {
        & $Exe @ArgList | Out-Host
        return [int]$LASTEXITCODE
    } finally {
        $ErrorActionPreference = $prev
    }
}

function Invoke-NativeCapture([string]$Exe, [string[]]$ArgList) {
    $prev = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    try {
        $output = (& $Exe @ArgList 2>&1 | Out-String).Trim()
        return @{
            ExitCode = $LASTEXITCODE
            Output   = $output
        }
    } finally {
        $ErrorActionPreference = $prev
    }
}

function Normalize-RemoteDirForBash([string]$Dir) {
    $trimmed = $Dir.TrimEnd('/')
    if ($trimmed -eq "~" -or $trimmed -eq "") {
        return '$HOME'
    }
    if ($trimmed.StartsWith("~/")) {
        return '$HOME/' + $trimmed.Substring(2)
    }
    return $trimmed
}

function Normalize-RemoteDirForScp([string]$Dir) {
    $trimmed = $Dir.TrimEnd('/')
    if ($trimmed -eq "~" -or $trimmed -eq "") {
        return "."
    }
    if ($trimmed.StartsWith("~/")) {
        return $trimmed.Substring(2)
    }
    return $trimmed
}

function Quote-PosixArg([string]$Arg) {
    return "'" + $Arg.Replace("'", "'\''") + "'"
}

function Join-QuotedArgs([string[]]$ArgsList) {
    if (-not $ArgsList -or $ArgsList.Count -eq 0) {
        return ""
    }
    return ($ArgsList | ForEach-Object { Quote-PosixArg $_ }) -join " "
}

function Ensure-MutagenSynced {
    $beta = "${RemoteHost}:${RemoteDir}"
    $createArgs = @(
        "sync", "create",
        "--name", $SessionName,
        "--mode", "one-way-replica",
        "--ignore-vcs",
        "--ignore", ".git",
        "--ignore", "/target",
        "--ignore", "/third_party/UniPN/target",
        "--ignore", "/third_party/UniPN/fuzz/target",
        "--ignore", "/third_party/UniPN/fuzz/corpus",
        "--ignore", "/third_party/UniPN/fuzz/artifacts",
        "--ignore", ".DS_Store",
        "--ignore", "*.swp",
        "--compression", "zstandard",
        "--default-file-mode-beta", "0644",
        "--default-directory-mode-beta", "0755",
        $RepoRoot,
        $beta
    )

    if ($DryRun) {
        Write-Output "[remote-run] Dry-run Mutagen sync for session '$SessionName': $RepoRoot -> $beta"
        Write-Output ("[remote-run] Would ensure daemon running, create session if absent, resume if paused, and run: mutagen sync flush " + $SessionName)
        return
    }

    $daemonExit = Invoke-Native $MutagenExe @("daemon", "start")
    if ($daemonExit -ne 0) {
        throw "Failed to start Mutagen daemon (exit $daemonExit)."
    }

    $probe = Invoke-NativeCapture $MutagenExe @("sync", "list", $SessionName)
    if ($probe.ExitCode -ne 0) {
        Write-Output "[remote-run] Creating Mutagen session '$SessionName': $RepoRoot -> $beta"
        $createExit = Invoke-Native $MutagenExe $createArgs
        if ($createExit -ne 0) {
            throw "Failed to create Mutagen session '$SessionName' (exit $createExit)."
        }
    } else {
        $pausedCheck = Invoke-NativeCapture $MutagenExe @("sync", "list", $SessionName, "--template", "{{range .}}{{.Paused}}{{end}}")
        if ($pausedCheck.ExitCode -eq 0 -and $pausedCheck.Output -eq "true") {
            Write-Output "[remote-run] Resuming paused Mutagen session '$SessionName'"
            $resumeExit = Invoke-Native $MutagenExe @("sync", "resume", $SessionName)
            if ($resumeExit -ne 0) {
                throw "Failed to resume Mutagen session '$SessionName' (exit $resumeExit)."
            }
        }
    }

    Write-Output "[remote-run] Flushing Mutagen session '$SessionName'"
    $flushExit = 1
    for ($attempt = 0; $attempt -lt 30; $attempt++) {
        $flushExit = Invoke-Native $MutagenExe @("sync", "flush", $SessionName)
        if ($flushExit -eq 0) {
            break
        }
        Start-Sleep -Seconds 1
    }
    if ($flushExit -ne 0) {
        throw "Failed to flush Mutagen session '$SessionName' (exit $flushExit)."
    }
}

switch ($Scenario) {
    "sync-only" {
        Ensure-MutagenSynced
        exit 0
    }
    "sync-status" {
        $code = Invoke-Native $MutagenExe @("sync", "list", $SessionName)
        exit $code
    }
    "sync-pause" {
        if ($DryRun) {
            Write-Output "[remote-run] Dry-run: mutagen sync pause $SessionName"
            exit 0
        }
        $code = Invoke-Native $MutagenExe @("sync", "pause", $SessionName)
        exit $code
    }
    "sync-stop" {
        if ($DryRun) {
            Write-Output "[remote-run] Dry-run: mutagen sync terminate $SessionName"
            exit 0
        }
        $code = Invoke-Native $MutagenExe @("sync", "terminate", $SessionName)
        exit $code
    }
}

$RemoteDirBash = Normalize-RemoteDirForBash $RemoteDir
$RemoteDirScp = Normalize-RemoteDirForScp $RemoteDir

if (-not $NoSync) {
    Ensure-MutagenSynced
}

$hasPackageFilter = $false
if ($ExtraArgs) {
    foreach ($arg in $ExtraArgs) {
        if ($arg -eq "-p" -or $arg -eq "--package" -or $arg.StartsWith("--package=") -or ($arg.StartsWith("-p") -and $arg.Length -gt 2)) {
            $hasPackageFilter = $true
            break
        }
    }
}
$workspaceFlag = if ($hasPackageFilter) { "" } else { " --workspace" }

$quotedExtra = Join-QuotedArgs $ExtraArgs
$scenarioCmd = switch ($Scenario) {
    "test" {
        if ($quotedExtra) { "cargo test$workspaceFlag $quotedExtra" } else { "cargo test --workspace" }
    }
    "clippy" {
        if ($quotedExtra) { "cargo clippy$workspaceFlag --all-targets -- -D warnings $quotedExtra" } else { "cargo clippy --workspace --all-targets -- -D warnings" }
    }
    "check" {
        if ($quotedExtra) { "cargo check$workspaceFlag --all-targets $quotedExtra" } else { "cargo check --workspace --all-targets" }
    }
    "bench" {
        if ($quotedExtra) { "cargo test -p concir-cli --test bench_suite -- --nocapture $quotedExtra" } else { "cargo test -p concir-cli --test bench_suite -- --nocapture" }
    }
    "unipn-test" {
        if ($quotedExtra) { "cargo test --manifest-path third_party/UniPN/Cargo.toml --all-features $quotedExtra" } else { "cargo test --manifest-path third_party/UniPN/Cargo.toml --all-features" }
    }
    "unipn-fuzz" {
        $target = if ($ExtraArgs.Count -ge 1) { $ExtraArgs[0] } else { "roundtrip_json" }
        $secs = if ($ExtraArgs.Count -ge 2) { $ExtraArgs[1] } else { "60" }
        $rest = if ($ExtraArgs.Count -ge 3) { $ExtraArgs[2..($ExtraArgs.Count - 1)] } else { @() }
        $quotedTarget = Quote-PosixArg $target
        $quotedTime = Quote-PosixArg "-max_total_time=$secs"
        $quotedRest = Join-QuotedArgs $rest
        if ($quotedRest) {
            "(cd third_party/UniPN && cargo +nightly fuzz run $quotedTarget -- $quotedTime $quotedRest)"
        } else {
            "(cd third_party/UniPN && cargo +nightly fuzz run $quotedTarget -- $quotedTime)"
        }
    }
    "exec" {
        $Command
    }
}

$lines = @(
    "set -euo pipefail",
    'export PATH="$HOME/.cargo/bin:$HOME/.local/bin:/usr/local/bin:$PATH"'
)
if ($Toolchain) {
    $lines += "export RUSTUP_TOOLCHAIN=" + (Quote-PosixArg $Toolchain)
}
$lines += "cd `"$RemoteDirBash`""
$lines += $scenarioCmd

$script = ($lines -join "`n") + "`n"

$remoteExit = 0
if ($DryRun) {
    Write-Output "[remote-run] Dry-run remote script on ${RemoteHost}:"
    Write-Output $script
} else {
    Write-Output "[remote-run] Running scenario '$Scenario' on ${RemoteHost}:${RemoteDir}"
    $b64 = [Convert]::ToBase64String([System.Text.Encoding]::UTF8.GetBytes($script))
    $remoteExit = Invoke-Native $SshExe ($SshOpts + @($RemoteHost, "printf '%s' '$b64' | base64 -d | bash -s"))
}

if ($Pull) {
    $rel = ($Pull -replace '\\', '/').Trim()
    while ($rel.StartsWith("./")) {
        $rel = $rel.Substring(2)
    }
    $rel = $rel.TrimStart('/')
    $cleanRel = $rel.TrimEnd('/')
    if (-not $cleanRel -or $cleanRel -eq ".." -or $cleanRel.StartsWith("../") -or $cleanRel.Contains("/../")) {
        throw "Invalid -Pull relative path '$Pull'."
    }

    $localTargetWin = Join-Path $RepoRoot ($cleanRel -replace '/', '\')
    $localParentWin = Split-Path -Parent $localTargetWin
    if (-not $localParentWin) {
        $localParentWin = $RepoRoot
    }
    $pullSrc = "${RemoteHost}:${RemoteDirScp}/${cleanRel}"

    if ($DryRun) {
        Write-Output "[remote-run] Dry-run pull: scp -r -o BatchMode=yes -o ConnectTimeout=10 $pullSrc $localParentWin"
    } else {
        New-Item -ItemType Directory -Force -Path $localParentWin | Out-Null
        Write-Output "[remote-run] Pulling $pullSrc -> $localParentWin"
        $pullExit = Invoke-Native $ScpExe (@("-r") + $SshOpts + @($pullSrc, $localParentWin))
        if ($pullExit -ne 0 -and $remoteExit -eq 0) {
            $remoteExit = $pullExit
        }
    }
}

exit $remoteExit
