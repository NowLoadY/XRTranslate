[CmdletBinding()]
param(
    # Declarative manifest listing bundled models and runtimes.
    [string]$BundleConfig,
    # Reuse an existing fresh staged release directory instead of rebuilding native binaries.
    [string]$Package,
    [switch]$SkipBaseBuild,
    # Build Cargo binaries in a separate directory from a running development client.
    [string]$TargetDirectory,
    # Directory where the offline Setup executable is written.
    [string]$OutputDirectory = 'dist',
    # Optional custom root containing pre-downloaded models/ (defaults to project root).
    [string]$ModelsRoot,
    # Download missing llama.cpp CUDA / Vulkan runtime archives into third_party/llama.cpp/.
    [switch]$DownloadMissingRuntimes,
    # Validate all declared models, licenses, and runtime archives without compiling Setup.
    [switch]$ValidateOnly,
    [string]$OnnxRuntimeCpu,
    [string]$VcRuntimeDirectory,
    [string]$Iscc
)

$ErrorActionPreference = 'Stop'
$utf8NoBom = [Text.UTF8Encoding]::new($false)
$projectRoot = Split-Path $PSScriptRoot -Parent
if (-not $BundleConfig) {
    $BundleConfig = Join-Path $projectRoot 'scripts\packaging\windows\offline-bundle.json'
}
$BundleConfig = [IO.Path]::GetFullPath($BundleConfig)
if (-not (Test-Path -LiteralPath $BundleConfig -PathType Leaf)) {
    throw "Offline bundle manifest was not found: $BundleConfig"
}
if (-not $ModelsRoot) {
    $ModelsRoot = $projectRoot
}
$ModelsRoot = [IO.Path]::GetFullPath($ModelsRoot)
if (-not [IO.Path]::IsPathRooted($OutputDirectory)) {
    $OutputDirectory = Join-Path $projectRoot $OutputDirectory
}
$OutputDirectory = [IO.Path]::GetFullPath($OutputDirectory)

$bundle = [IO.File]::ReadAllText($BundleConfig, $utf8NoBom) | ConvertFrom-Json
$config = [IO.File]::ReadAllText((Join-Path $projectRoot 'config.json'), $utf8NoBom) | ConvertFrom-Json
$catalog = [IO.File]::ReadAllText((Join-Path $projectRoot 'crates\xrtranslate-assets\model_catalog.json'), $utf8NoBom) | ConvertFrom-Json

function Get-CatalogModel {
    param([Parameter(Mandatory)][string]$AssetId)
    $entry = $catalog | Where-Object { $_.id -eq $AssetId } | Select-Object -First 1
    if (-not $entry) {
        throw "Model asset '$AssetId' declared in $BundleConfig was not found in crates\xrtranslate-assets\model_catalog.json."
    }
    return $entry
}

# 1. Resolve and validate declared models before spending time building binaries.
$declaredModelIds = [Collections.Generic.List[string]]::new()
if ($bundle.models.asr.asset_id) { $declaredModelIds.Add([string]$bundle.models.asr.asset_id) }
if ($bundle.models.translation.asset_id) { $declaredModelIds.Add([string]$bundle.models.translation.asset_id) }
foreach ($extra in @($bundle.models.extra_asset_ids)) {
    if ($extra -and -not $declaredModelIds.Contains([string]$extra)) {
        $declaredModelIds.Add([string]$extra)
    }
}
if ($declaredModelIds.Count -eq 0) {
    throw "Offline bundle manifest declares no models: $BundleConfig"
}

Write-Host "Offline bundle manifest: $BundleConfig"
$missingItems = [Collections.Generic.List[string]]::new()
foreach ($assetId in $declaredModelIds) {
    $model = Get-CatalogModel -AssetId $assetId
    Write-Host ("  Model: {0} ({1}) -> models\{2}" -f $model.id, $model.label, $model.relative_directory)
    foreach ($req in $model.required_files) {
        $relative = Join-Path (Join-Path 'models' $model.relative_directory) $req.relative_path
        $fullPath = Join-Path $ModelsRoot $relative
        if (-not (Test-Path -LiteralPath $fullPath -PathType Leaf)) {
            $missingItems.Add("Model file missing: $fullPath (install via xrtranslate-installer install $($model.id))")
        } else {
            $item = Get-Item -LiteralPath $fullPath
            if ($req.bytes -and $item.Length -ne [int64]$req.bytes) {
                $missingItems.Add("Model file size mismatch: $fullPath (expected $($req.bytes) bytes, found $($item.Length))")
            }
        }
    }
}

# 2. Resolve and validate declared runtimes (latest CUDA + Vulkan only; no legacy CUDA versions).
$llamaDownloads = @($config.model_manager.llama_cpp.downloads | Where-Object { $_.target -eq 'windows-x86_64' })
$runtimeArchiveDir = Join-Path $projectRoot 'third_party\llama.cpp'
$requiredArchives = [Collections.Generic.List[object]]::new()

if ($bundle.runtimes.include_latest_cuda) {
    $cudaServer = $llamaDownloads |
        Where-Object { $_.kind -eq 'server-cuda' } |
        Sort-Object { [version]$_.cuda_version } -Descending |
        Select-Object -First 1
    if (-not $cudaServer) {
        throw 'config.json does not declare any Windows server-cuda runtime.'
    }
    $cudaRuntime = $llamaDownloads |
        Where-Object { $_.kind -eq 'cuda-runtime' -and $_.cuda_version -eq $cudaServer.cuda_version } |
        Select-Object -First 1
    if (-not $cudaRuntime) {
        throw "config.json is missing cuda-runtime for CUDA $($cudaServer.cuda_version)."
    }
    Write-Host ("  Runtime (CUDA latest): {0} + {1} (CUDA {2})" -f $cudaServer.name, $cudaRuntime.name, $cudaServer.cuda_version)
    $requiredArchives.Add($cudaServer)
    $requiredArchives.Add($cudaRuntime)
}

if ($bundle.runtimes.include_vulkan) {
    $vulkanServer = $llamaDownloads |
        Where-Object { $_.kind -eq 'server-vulkan' } |
        Select-Object -First 1
    if (-not $vulkanServer) {
        throw 'config.json does not declare any Windows server-vulkan runtime.'
    }
    Write-Host ("  Runtime (Vulkan): {0}" -f $vulkanServer.name)
    $requiredArchives.Add($vulkanServer)
}

if ($requiredArchives.Count -eq 0) {
    throw "Offline bundle manifest enables neither CUDA nor Vulkan runtimes: $BundleConfig"
}

$licenseFile = Join-Path $runtimeArchiveDir 'LICENSE'
if (-not (Test-Path -LiteralPath $licenseFile -PathType Leaf)) {
    $missingItems.Add("Missing llama.cpp LICENSE file: $licenseFile")
}

foreach ($asset in $requiredArchives) {
    $archivePath = Join-Path $runtimeArchiveDir $asset.name
    if (-not (Test-Path -LiteralPath $archivePath -PathType Leaf)) {
        if ($DownloadMissingRuntimes) {
            New-Item -ItemType Directory -Path $runtimeArchiveDir -Force | Out-Null
            Write-Host "Downloading missing runtime archive: $($asset.name)..."
            $tmpPath = "$archivePath.download"
            try {
                Invoke-WebRequest -Uri $asset.url -OutFile $tmpPath -UseBasicParsing
                Move-Item -LiteralPath $tmpPath -Destination $archivePath -Force
            } catch {
                if (Test-Path -LiteralPath $tmpPath) { Remove-Item -LiteralPath $tmpPath -Force -ErrorAction SilentlyContinue }
                throw "Failed to download $($asset.url): $($_.Exception.Message)"
            }
        } else {
            $missingItems.Add("Runtime archive missing: $archivePath (URL: $($asset.url) — or pass -DownloadMissingRuntimes)")
            continue
        }
    }
    $item = Get-Item -LiteralPath $archivePath
    if ($asset.bytes -and $item.Length -ne [int64]$asset.bytes) {
        $missingItems.Add("Runtime archive size mismatch: $archivePath (expected $($asset.bytes) bytes, found $($item.Length))")
    }
}

if ($missingItems.Count -gt 0) {
    Write-Host ''
    Write-Host 'Offline bundle preflight failed. Missing or invalid inputs:' -ForegroundColor Red
    foreach ($msg in $missingItems) {
        Write-Host "  - $msg" -ForegroundColor Red
    }
    throw "Offline bundle validation failed with $($missingItems.Count) issue(s)."
}

# 3. Resolve or build the base staged release directory via scripts/build-windows-release.ps1.
if (-not $Package) {
    $cargoToml = [IO.File]::ReadAllText((Join-Path $projectRoot 'Cargo.toml'), $utf8NoBom)
    if ($cargoToml -notmatch '(?m)^version\s*=\s*"([^"]+)"') {
        throw 'Could not determine workspace version from Cargo.toml.'
    }
    $workspaceVersion = $Matches[1]
    $Package = Join-Path $projectRoot "dist\XRTranslate-v$workspaceVersion-win-x64"
}
$Package = [IO.Path]::GetFullPath($Package)

if (-not $SkipBaseBuild) {
    $baseArgs = @{
        Output  = $Package
        Replace = $true
    }
    if ($ValidateOnly) { $baseArgs['ValidateOnly'] = $true }
    if ($TargetDirectory) { $baseArgs['TargetDirectory'] = $TargetDirectory }
    if ($OnnxRuntimeCpu) { $baseArgs['OnnxRuntimeCpu'] = $OnnxRuntimeCpu }
    if ($VcRuntimeDirectory) { $baseArgs['VcRuntimeDirectory'] = $VcRuntimeDirectory }
    Write-Host 'Step 1/2: Preparing base Windows release package via scripts\build-windows-release.ps1...'
    & (Join-Path $PSScriptRoot 'build-windows-release.ps1') @baseArgs
    if ($LASTEXITCODE -ne 0) {
        exit $LASTEXITCODE
    }
} elseif (-not (Test-Path -LiteralPath $Package -PathType Container)) {
    throw "Base release package directory was not found: $Package (remove -SkipBaseBuild to build it)."
}

if ($ValidateOnly) {
    Write-Host 'Offline bundle inputs and base release inputs validated successfully.' -ForegroundColor Green
    return
}

# 4. Assemble the offline Setup installer using scripts/build-windows-distribution.ps1.
Write-Host 'Step 2/2: Compiling all-in-one offline Setup installer...'
$distArgs = @{
    Package             = $Package
    Format              = 'Setup'
    OutputDirectory     = $OutputDirectory
    Offline             = $true
    OfflineBundleConfig = $BundleConfig
    OfflineModelsRoot   = $ModelsRoot
}
if ($Iscc) { $distArgs['Iscc'] = $Iscc }
& (Join-Path $projectRoot 'scripts\build-windows-distribution.ps1') @distArgs
if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
}
