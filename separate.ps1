[CmdletBinding()]
param(
    [Parameter(Mandatory = $true, ParameterSetName = "Files")]
    [Alias("f")]
    [string[]]$Files,
    [Parameter(Mandatory = $true, ParameterSetName = "Project")]
    [Alias("p")]
    [string]$ProjectDirectory,
    [Alias("d")]
    [string]$Directory,
    [ValidateSet("auto", "cpu", "gpu")]
    [string]$Device
)

$ErrorActionPreference = "Stop"
if ($env:K3_WAIT_FOR_JOB -eq "1") {
    if ([Console]::ReadLine() -ne "start") { exit 1 }
    Remove-Item Env:K3_WAIT_FOR_JOB
}
Set-StrictMode -Version Latest
# The GUI reads Windows PowerShell 5.1 diagnostics as UTF-8.
$OutputEncoding = New-Object System.Text.UTF8Encoding($false)
try { [Console]::OutputEncoding = $OutputEncoding } catch { }

function ConvertTo-Boolean {
    param([Parameter(Mandatory = $true)][string]$Value, [string]$Name)
    switch ($Value.ToLowerInvariant()) {
        { $_ -in @("1", "true", "yes", "on") } { return $true }
        { $_ -in @("0", "false", "no", "off") } { return $false }
        default { throw "$Name must be true or false." }
    }
}

function Get-PropertyValue {
    param(
        [AllowNull()][object]$Object,
        [Parameter(Mandatory = $true)][string]$Name,
        [AllowNull()][object]$Default
    )

    if ($null -ne $Object -and $null -ne $Object.PSObject.Properties[$Name]) {
        return $Object.PSObject.Properties[$Name].Value
    }
    return $Default
}

function Invoke-K3 {
    param([Parameter(Mandatory = $true)][string[]]$Arguments)
    & $script:K3Bin @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw "k3.exe failed (exit code $LASTEXITCODE)."
    }
}

function Write-SeparationOutputs {
    param([Parameter(Mandatory = $true)][string]$Project)

    $document = Get-Content -LiteralPath (Join-Path $Project "project.json") -Raw -Encoding UTF8 | ConvertFrom-Json
    if ($document.separation.status -ne "ready") {
        throw "Project has no ready separation manifest: $Project"
    }
    $details = $document.separation.details
    foreach ($output in @(
        @{ Label = "Lead vocals"; Name = "vocals" },
        @{ Label = "Backing vocals"; Name = "backing_vocals" },
        @{ Label = "Accompaniment"; Name = "accompaniment" }
    )) {
        $relative = Get-PropertyValue -Object $details -Name $output.Name -Default $null
        if (-not [string]::IsNullOrWhiteSpace($relative)) {
            $nativeRelative = $relative -replace "/", [IO.Path]::DirectorySeparatorChar
            Write-Host "  $($output.Label): $(Join-Path $Project $nativeRelative)"
        }
    }
}

$configPath = Join-Path $PSScriptRoot "config.json"
$config = if (Test-Path -LiteralPath $configPath -PathType Leaf) {
    Get-Content -LiteralPath $configPath -Raw -Encoding UTF8 | ConvertFrom-Json
} else {
    $null
}
$separationConfig = if ($null -ne $config) {
    Get-PropertyValue -Object $config -Name "separation" -Default $null
} else {
    $null
}
$selectedDevice = if (-not [string]::IsNullOrWhiteSpace($Device)) {
    $Device
} elseif (-not [string]::IsNullOrWhiteSpace($env:K3_DEVICE)) {
    $env:K3_DEVICE
} else {
    Get-PropertyValue -Object $separationConfig -Name "device" -Default "auto"
}
if ($selectedDevice -notin @("auto", "cpu", "gpu")) {
    throw "Device must be auto, cpu, or gpu."
}
$selectedDevice = ([string]$selectedDevice).ToLowerInvariant()
$env:K3_DEVICE = $selectedDevice

if ([string]::IsNullOrWhiteSpace($Directory)) {
    if (-not [string]::IsNullOrWhiteSpace($env:K3_OUTPUT_DIR)) {
        $Directory = $env:K3_OUTPUT_DIR
    } elseif ($null -ne $config) {
        $Directory = Get-PropertyValue -Object $config -Name "projects_root" -Default $null
    } else {
        throw "Project root is missing; use -d or set K3_OUTPUT_DIR."
    }
}
if ([string]::IsNullOrWhiteSpace($Directory)) {
    throw "Project root is missing; use -d, set K3_OUTPUT_DIR or configure projects_root."
}
New-Item -ItemType Directory -Force -Path $Directory | Out-Null
$projectsRoot = (Resolve-Path -LiteralPath $Directory).Path

$script:K3Bin = if (-not [string]::IsNullOrWhiteSpace($env:K3_BIN)) {
    $env:K3_BIN
} else {
    Join-Path $PSScriptRoot "k3.exe"
}
if (-not (Test-Path -LiteralPath $script:K3Bin -PathType Leaf)) {
    throw "k3.exe not found: $script:K3Bin"
}

$bundledWorker = Join-Path $PSScriptRoot "k3-separator.exe"
$defaultWorker = if (Test-Path -LiteralPath $bundledWorker -PathType Leaf) {
    $bundledWorker
} else {
    Join-Path $PSScriptRoot ".venv-separator\Scripts\k3-separator.exe"
}
$worker = if (-not [string]::IsNullOrWhiteSpace($env:K3_WORKER)) {
    $env:K3_WORKER
} elseif ($null -ne $config) {
    Get-PropertyValue -Object $separationConfig -Name "worker" -Default $defaultWorker
} else {
    $defaultWorker
}
if ($worker -eq "k3-separator" -and (Test-Path -LiteralPath $bundledWorker -PathType Leaf)) {
    $worker = $bundledWorker
}
if (-not [IO.Path]::IsPathRooted($worker)) {
    $worker = Join-Path $PSScriptRoot $worker
}
if (-not (Test-Path -LiteralPath $worker -PathType Leaf)) {
    throw "Windows separation worker not found: $worker. Run .\install-separator.ps1 first."
}

$plan = $null
$workerDirectory = Split-Path -Parent $worker
$workerPlan = if ((Split-Path -Leaf $workerDirectory) -eq "Scripts") {
    Join-Path (Split-Path -Parent $workerDirectory) "k3-hardware.json"
}
foreach ($planPath in @(
    $workerPlan,
    (Join-Path $PSScriptRoot "runtime\python\k3-hardware.json"),
    (Join-Path $PSScriptRoot ".venv-separator\k3-hardware.json")
)) {
    if ($planPath -and (Test-Path -LiteralPath $planPath -PathType Leaf)) {
        try {
            $candidate = Get-Content -LiteralPath $planPath -Raw -Encoding UTF8 | ConvertFrom-Json
            if ((Get-PropertyValue -Object $candidate -Name "schema_version" -Default 0) -eq 1) {
                $plan = $candidate
                break
            }
        } catch { Write-Warning "Could not read runtime recommendations: $planPath" }
    }
}
$recommendations = Get-PropertyValue -Object $plan -Name "separation" -Default $null
$runtimeBackend = Get-PropertyValue -Object $plan -Name "backend" -Default "cpu"
$recommendedProfile = Get-PropertyValue -Object $recommendations -Name "profile" -Default "quality"
if ($selectedDevice -eq "cpu" -or ($selectedDevice -eq "gpu" -and
    ($null -eq $recommendations -or $runtimeBackend -eq "cpu"))) {
    $recommendations = [PSCustomObject]@{
        profile = "fast"; model = "uvr-mdx-karaoke-2"
        segment_size = $(if ($selectedDevice -eq "cpu") { 256 } else { 128 })
        autocast = $false
    }
    $recommendedProfile = "fast"
}
$configuredProfile = Get-PropertyValue -Object $separationConfig -Name "profile" -Default $recommendedProfile
$profile = if (-not [string]::IsNullOrWhiteSpace($env:K3_PROFILE)) {
    $env:K3_PROFILE
} else {
    $configuredProfile
}
$model = if (-not [string]::IsNullOrWhiteSpace($env:K3_MODEL)) {
    $env:K3_MODEL
} elseif ($profile -eq $configuredProfile) {
    $defaultModel = if ($profile -eq $recommendedProfile) {
        Get-PropertyValue -Object $recommendations -Name "model" -Default $null
    } else { $null }
    Get-PropertyValue -Object $separationConfig -Name "model" -Default $defaultModel
} else {
    $null
}
$modelDir = if (-not [string]::IsNullOrWhiteSpace($env:K3_MODEL_DIR)) {
    $env:K3_MODEL_DIR
} elseif ($null -ne $config) {
    Get-PropertyValue -Object $separationConfig -Name "model_dir" -Default $null
} else {
    $null
}
$useRecommendations = $profile -eq $recommendedProfile -and
    $model -eq (Get-PropertyValue -Object $recommendations -Name "model" -Default $null)
$defaultSegment = if ($useRecommendations) {
    Get-PropertyValue -Object $recommendations -Name "segment_size" -Default $null
} else { $null }
$defaultAutocast = if ($useRecommendations) {
    Get-PropertyValue -Object $recommendations -Name "autocast" -Default $true
} else { $true }
$configuredSegment = Get-PropertyValue -Object $separationConfig -Name "segment_size" -Default $defaultSegment
$configuredAutocast = Get-PropertyValue -Object $separationConfig -Name "autocast" -Default $null
# Older source installers copied the CPU preset into config.json without marking it.
# Let the accelerator pick its own segment for that complete preset. An environment override still wins.
$usingAccelerator = $selectedDevice -eq "gpu" -or ($selectedDevice -eq "auto" -and $runtimeBackend -eq "cuda")
$legacyCpuPreset = $usingAccelerator -and $configuredProfile -eq "fast" -and $configuredSegment -eq 256 -and
    (Get-PropertyValue -Object $separationConfig -Name "model" -Default $null) -eq "uvr-mdx-karaoke-2" -and
    $configuredAutocast -is [bool] -and -not $configuredAutocast
$segmentSize = if (-not [string]::IsNullOrWhiteSpace($env:K3_SEGMENT_SIZE)) {
    $env:K3_SEGMENT_SIZE
} elseif ($profile -eq $configuredProfile) {
    if ($legacyCpuPreset) { $defaultSegment } else { $configuredSegment }
} else {
    $null
}
$autocast = if (-not [string]::IsNullOrWhiteSpace($env:K3_AUTOCAST)) {
    ConvertTo-Boolean -Value $env:K3_AUTOCAST -Name "K3_AUTOCAST"
} elseif ($null -ne $config) {
    [bool](Get-PropertyValue -Object $separationConfig -Name "autocast" -Default $defaultAutocast)
} else {
    [bool]$defaultAutocast
}
$preserveBackingVocals = if (-not [string]::IsNullOrWhiteSpace($env:K3_PRESERVE_BACKING_VOCALS)) {
    ConvertTo-Boolean -Value $env:K3_PRESERVE_BACKING_VOCALS -Name "K3_PRESERVE_BACKING_VOCALS"
} else {
    [bool](Get-PropertyValue -Object $separationConfig -Name "preserve_backing_vocals" -Default $true)
}
$logDir = Get-PropertyValue -Object $separationConfig -Name "log_dir" -Default $null
if (-not [string]::IsNullOrWhiteSpace($logDir)) {
    $env:K3_LOG_DIR = $logDir
}

$inputs = @()
$projects = @()
if ($PSCmdlet.ParameterSetName -eq "Project") {
    $resolved = (Resolve-Path -LiteralPath $ProjectDirectory -ErrorAction Stop).Path
    if ((Split-Path -Parent $resolved) -ne $projectsRoot -or
        -not (Test-Path -LiteralPath (Join-Path $resolved "project.json") -PathType Leaf)) {
        throw "Invalid project directory: $ProjectDirectory"
    }
    $inputs += $resolved
    $projects += $resolved
}
$seen = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
foreach ($file in $Files) {
    $resolved = (Resolve-Path -LiteralPath $file -ErrorAction Stop).Path
    if (-not (Test-Path -LiteralPath $resolved -PathType Leaf)) {
        throw "Audio file not found: $file"
    }
    $name = [IO.Path]::GetFileNameWithoutExtension($resolved)
    if (-not $seen.Add($name)) {
        throw "Multiple inputs map to the same project: $name"
    }
    $project = Join-Path $projectsRoot $name
    if ((Test-Path -LiteralPath $project) -and
        -not (Test-Path -LiteralPath (Join-Path $project "project.json") -PathType Leaf)) {
        throw "Destination exists but is not a valid project: $project"
    }
    $inputs += $resolved
    $projects += $project
}

for ($index = 0; $index -lt $inputs.Count; $index++) {
    $input = $inputs[$index]
    $project = $projects[$index]
    $title = Split-Path -Leaf $project
    $replacing = Test-Path -LiteralPath (Join-Path $project "project.json") -PathType Leaf
    if ($replacing) {
        if ($env:K3_NO_OVERWRITE -eq "1") {
            throw "project already exists; refusing to replace stems: $project"
        }
        Write-Host "Separating again with current settings: $title"
    } elseif ($PSCmdlet.ParameterSetName -eq "Project") {
        throw "Project disappeared: $project"
    } else {
        Write-Host "Creating project: $title"
        Invoke-K3 -Arguments @("new", "--root", $project, "--song", $input, "--title", $title)
    }

    $arguments = @("separate", "--project", $project, "--profile", $profile, "--worker", $worker,
                   "--device", $selectedDevice)
    if ($replacing) {
        $arguments += "--overwrite"
    }
    if (-not [string]::IsNullOrWhiteSpace($model)) {
        $arguments += @("--model", $model)
    }
    if (-not [string]::IsNullOrWhiteSpace($modelDir)) {
        $arguments += @("--model-dir", $modelDir)
    }
    if ($null -ne $segmentSize) {
        $arguments += @("--segment-size", [string]$segmentSize)
    }
    if (-not $autocast) {
        $arguments += "--no-autocast"
    }
    if (-not $preserveBackingVocals) {
        $arguments += "--no-preserve-backing-vocals"
    }
    Invoke-K3 -Arguments $arguments

    Write-Host "Complete: $project"
    Write-SeparationOutputs -Project $project
}
