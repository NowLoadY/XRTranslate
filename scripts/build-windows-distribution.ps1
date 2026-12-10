[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Package,
    [ValidateSet('Setup', 'Msix', 'Steam')][string]$Format = 'Setup',
    [string]$OutputDirectory = 'dist',
    [switch]$CompatibilityZip,
    [switch]$Offline,
    [ValidateSet('Vulkan', 'Cuda')][string]$OfflineRuntime = 'Vulkan',
    [string]$OfflineBundleConfig,
    [string]$OfflineModelsRoot,
    [string]$Iscc,
    [string]$MakeAppx,
    # MSIX identity values come from Partner Center, not the repository name.
    [string]$IdentityName,
    [string]$Publisher,
    [string]$PublisherDisplayName,
    [uint32]$SteamAppId,
    [uint32]$SteamDepotId
)

$ErrorActionPreference = 'Stop'
$utf8NoBom = [Text.UTF8Encoding]::new($false)
$packageRoot = (Resolve-Path -LiteralPath $Package).Path
$packageRootPrefix = $packageRoot.TrimEnd('\', '/') + [IO.Path]::DirectorySeparatorChar
$outputRoot = [IO.Path]::GetFullPath($OutputDirectory)
$sourceRoot = Split-Path $PSScriptRoot -Parent
$runtimeDirectory = Join-Path $sourceRoot 'target\offline-runtimes'
$manifest = [IO.File]::ReadAllText((Join-Path $packageRoot 'release-manifest.json'), $utf8NoBom) | ConvertFrom-Json
$entrypoint = $manifest.entrypoints.client
if ($entrypoint -cnotmatch '^XRTranslate-v(\d+\.\d+\.\d+)\.exe$') {
    throw 'Use a standard Windows release directory with a stable version.'
}
$version = $Matches[1]
if ($manifest.python -ne $false -or -not (Test-Path -LiteralPath (Join-Path $packageRoot $entrypoint))) {
    throw 'The Windows release package is incomplete.'
}
if ((Test-Path -LiteralPath (Join-Path $packageRoot 'runtime\user-config.json')) -or
    (Test-Path -LiteralPath (Join-Path $packageRoot 'data-directory.txt'))) {
    throw 'Use a fresh release package, not an installed application with user data.'
}
$bundledPlugins = @(Get-ChildItem -LiteralPath (Join-Path $packageRoot 'plugins') -Directory)
foreach ($plugin in $bundledPlugins) {
    $definition = [IO.File]::ReadAllText((Join-Path $plugin.FullName 'plugin.json'), $utf8NoBom) | ConvertFrom-Json
    if ($definition.bundle_with_host -ne $true) { throw "Separately distributed plugin in package: $($plugin.Name)" }
}
if ($Format -eq 'Msix' -and (-not $IdentityName -or -not $Publisher -or -not $PublisherDisplayName)) {
    throw 'MSIX requires IdentityName, Publisher and PublisherDisplayName from Partner Center.'
}
if ($Format -eq 'Steam' -and (-not $SteamAppId -or -not $SteamDepotId)) {
    throw 'Steam requires the application and Windows depot IDs from Steamworks.'
}
& (Join-Path $PSScriptRoot 'test-windows-user-processes.ps1') -Directory (Join-Path $packageRoot 'bin')
$offlineFiles = [Collections.Generic.List[object]]::new()
$offlineUserConfigJson = $null
$offlineOutputSuffix = $null
$work = Join-Path ([IO.Path]::GetTempPath()) "xrtranslate-distribution-$([guid]::NewGuid())"
New-Item -ItemType Directory -Path $work | Out-Null
try {
if ($Offline) {
    if ($Format -ne 'Setup' -or $CompatibilityZip) {
        throw 'Offline resources require Setup without CompatibilityZip.'
    }
    $modelsRoot = if ($OfflineModelsRoot) { [IO.Path]::GetFullPath($OfflineModelsRoot) } else { $sourceRoot }
    $defaultBundlePath = Join-Path $sourceRoot 'scripts\packaging\windows\offline-bundle.json'
    $useBundleManifest = $OfflineBundleConfig -or ((-not $PSBoundParameters.ContainsKey('OfflineRuntime')) -and (Test-Path -LiteralPath $defaultBundlePath -PathType Leaf))

    $config = [IO.File]::ReadAllText((Join-Path $packageRoot 'config.json'), $utf8NoBom) | ConvertFrom-Json
    $downloads = @($config.model_manager.llama_cpp.downloads | Where-Object { $_.target -eq 'windows-x86_64' })

    function Stage-RuntimeArchive {
        param(
            [Parameter(Mandatory)][object]$Asset,
            [Parameter(Mandatory)][string]$Destination,
            [switch]$WriteServerReceipt
        )
        $archive = Join-Path $sourceRoot "third_party/llama.cpp/$($Asset.name)"
        if (-not (Test-Path -LiteralPath $archive -PathType Leaf)) {
            throw "Missing offline runtime archive: $archive"
        }
        $directory = Join-Path $runtimeDirectory ([IO.Path]::GetFileNameWithoutExtension($Asset.name))
        if (Test-Path -LiteralPath $directory) {
            Remove-Item -LiteralPath $directory -Recurse -Force
        }
        Expand-Archive -LiteralPath $archive -DestinationPath $directory -Force
        if ($Asset.executable) {
            Copy-Item -LiteralPath (Join-Path $sourceRoot 'third_party/llama.cpp/LICENSE') -Destination $directory -Force
        }
        foreach ($name in @($Asset.executable) + @($Asset.required_files) | Where-Object { $_ }) {
            Get-Item -LiteralPath (Join-Path $directory $name) | Out-Null
        }
        foreach ($prefix in $Asset.required_file_prefixes) {
            if (-not (Get-ChildItem -LiteralPath $directory -File -Filter "$prefix*.dll")) {
                throw "Missing CUDA dependency: $directory/$prefix*.dll"
            }
        }
        if ($Asset.executable -and -not (Get-ChildItem -LiteralPath $directory -File -Filter 'LICENSE*')) {
            throw "Missing runtime license: $directory"
        }
        foreach ($file in Get-ChildItem -LiteralPath $directory -File |
            Where-Object { $_.Extension -eq '.dll' -or ($Asset.executable -and $_.Name -eq $Asset.executable) -or $_.Name -like 'LICENSE*' }) {
            $offlineFiles.Add(@{ Source = $file.FullName; Destination = Join-Path $Destination $file.Name })
        }
        if ($WriteServerReceipt) {
            $receiptObj = @{
                slots = @{
                    server = @{
                        name  = [string]$Asset.name
                        bytes = [int64]$Asset.bytes
                    }
                }
            }
            $receiptSafe = ($Destination -replace '[\\/]+', '_')
            $receiptPath = Join-Path $work "receipt-$receiptSafe.json"
            [IO.File]::WriteAllText($receiptPath, ($receiptObj | ConvertTo-Json -Depth 5), $utf8NoBom)
            $offlineFiles.Add(@{ Source = $receiptPath; Destination = Join-Path $Destination '.xrtranslate-archive.json' })
        }
    }

    if ($useBundleManifest) {
        $bundlePath = if ($OfflineBundleConfig) { [IO.Path]::GetFullPath($OfflineBundleConfig) } else { $defaultBundlePath }
        $bundle = [IO.File]::ReadAllText($bundlePath, $utf8NoBom) | ConvertFrom-Json
        $catalog = [IO.File]::ReadAllText((Join-Path $sourceRoot 'crates\xrtranslate-assets\model_catalog.json'), $utf8NoBom) | ConvertFrom-Json
        $offlineOutputSuffix = if ($bundle.output_suffix) { [string]$bundle.output_suffix } else { '-offline' }

        $modelIds = [Collections.Generic.List[string]]::new()
        if ($bundle.models.asr.asset_id) { $modelIds.Add([string]$bundle.models.asr.asset_id) }
        if ($bundle.models.translation.asset_id) { $modelIds.Add([string]$bundle.models.translation.asset_id) }
        foreach ($extra in @($bundle.models.extra_asset_ids)) {
            if ($extra -and -not $modelIds.Contains([string]$extra)) { $modelIds.Add([string]$extra) }
        }
        $seenDestinations = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
        $manifestPackages = [Collections.Generic.List[object]]::new()
        foreach ($assetId in $modelIds) {
            $entry = $catalog | Where-Object { $_.id -eq $assetId } | Select-Object -First 1
            if (-not $entry) { throw "Unknown model asset ID in offline bundle manifest: $assetId" }
            $modelDirRel = Join-Path 'models' $entry.relative_directory
            $modelFilesManifest = [Collections.Generic.List[object]]::new()
            foreach ($req in $entry.required_files) {
                $relative = Join-Path $modelDirRel $req.relative_path
                $source = Get-Item -LiteralPath (Join-Path $modelsRoot $relative)
                if ($req.bytes -and $source.Length -ne [int64]$req.bytes) {
                    throw "Incomplete offline model file: $relative (expected $($req.bytes) bytes, got $($source.Length))"
                }
                if ($seenDestinations.Add($relative)) {
                    $offlineFiles.Add(@{ Source = $source.FullName; Destination = $relative })
                }
                $modelFilesManifest.Add(@{ path = $req.relative_path; bytes = [int64]$source.Length })
            }
            $modelDirFull = Join-Path $modelsRoot $modelDirRel
            foreach ($lic in Get-ChildItem -LiteralPath $modelDirFull -File -Filter 'LICENSE*' -ErrorAction SilentlyContinue) {
                $relative = Join-Path $modelDirRel $lic.Name
                if ($seenDestinations.Add($relative)) {
                    $offlineFiles.Add(@{ Source = $lic.FullName; Destination = $relative })
                }
            }
            $manifestPackages.Add(@{
                id        = $entry.id
                directory = ($modelDirRel -replace '\\', '/')
                files     = $modelFilesManifest
            })
        }

        if ($bundle.runtimes.include_latest_cuda) {
            $cudaServer = $downloads | Where-Object { $_.kind -eq 'server-cuda' } |
                Sort-Object { [version]$_.cuda_version } -Descending | Select-Object -First 1
            if (-not $cudaServer) { throw 'The package does not declare a Windows CUDA llama.cpp runtime.' }
            $cudaRuntime = $downloads | Where-Object { $_.kind -eq 'cuda-runtime' -and $_.cuda_version -eq $cudaServer.cuda_version } | Select-Object -First 1
            if (-not $cudaRuntime) { throw "Missing CUDA $($cudaServer.cuda_version) redistributable declaration." }
            Stage-RuntimeArchive -Asset $cudaServer -Destination "runtime/offline-runtimes/cuda-$($cudaServer.cuda_version)" -WriteServerReceipt
            Stage-RuntimeArchive -Asset $cudaRuntime -Destination "runtime/cuda/$($cudaServer.cuda_version)"
        }
        if ($bundle.runtimes.include_vulkan) {
            $vulkanServer = $downloads | Where-Object { $_.kind -eq 'server-vulkan' } | Select-Object -First 1
            if (-not $vulkanServer) { throw 'The package does not declare a Windows Vulkan llama.cpp runtime.' }
            Stage-RuntimeArchive -Asset $vulkanServer -Destination 'runtime/offline-runtimes/vulkan' -WriteServerReceipt
        }

        $userConfigObj = @{}
        if ($bundle.models.asr.provider -and $bundle.models.asr.asset_id) {
            $userConfigObj['asr'] = @{
                provider  = [string]$bundle.models.asr.provider
                providers = @{
                    ([string]$bundle.models.asr.provider) = @{
                        model_asset = [string]$bundle.models.asr.asset_id
                    }
                }
            }
        }
        if ($bundle.models.translation.provider -and $bundle.models.translation.asset_id) {
            $userConfigObj['translation'] = @{
                provider  = [string]$bundle.models.translation.provider
                providers = @{
                    ([string]$bundle.models.translation.provider) = @{
                        model_asset = [string]$bundle.models.translation.asset_id
                    }
                }
            }
        }
        if ($userConfigObj.Count -gt 0) {
            $offlineUserConfigJson = $userConfigObj | ConvertTo-Json -Depth 10
        }
        $manifest.models.included = $true
        $manifest.models.packages = $manifestPackages
    } else {
        foreach ($model in $manifest.models.packages) {
            foreach ($file in $model.files) {
                $relative = Join-Path $model.directory $file.path
                $source = Get-Item -LiteralPath (Join-Path $modelsRoot $relative)
                if ($source.Length -ne $file.bytes) { throw "Incomplete offline model: $relative" }
                $offlineFiles.Add(@{ Source = $source.FullName; Destination = $relative })
            }
        }
        $server = $downloads | Where-Object { $_.kind -eq "server-$($OfflineRuntime.ToLowerInvariant())" } |
            Sort-Object { [version]$(if ($_.cuda_version) { $_.cuda_version } else { '0.0' }) } -Descending |
            Select-Object -First 1
        if (-not $server) { throw "The package does not declare a Windows $OfflineRuntime runtime." }
        Stage-RuntimeArchive -Asset $server -Destination 'runtime/llama.cpp' -WriteServerReceipt
        if ($OfflineRuntime -eq 'Cuda') {
            $cuda = $downloads | Where-Object { $_.kind -eq 'cuda-runtime' -and $_.cuda_version -eq $server.cuda_version }
            if (-not $cuda) { throw "Missing CUDA $($server.cuda_version) redistributable declaration." }
            Stage-RuntimeArchive -Asset $cuda -Destination "runtime/cuda/$($server.cuda_version)"
        }
        foreach ($directory in $manifest.models.packages.directory) {
            foreach ($lic in Get-ChildItem -LiteralPath (Join-Path $modelsRoot $directory) -File -Filter 'LICENSE*' -ErrorAction SilentlyContinue) {
                $relative = Join-Path $directory $lic.Name
                $offlineFiles.Add(@{ Source = $lic.FullName; Destination = $relative })
            }
        }
        $manifest.models.included = $true
        $offlineOutputSuffix = "-offline-$($OfflineRuntime.ToLowerInvariant())"
    }
}
New-Item -ItemType Directory -Path $outputRoot -Force | Out-Null
    $manifest.entrypoints.client = 'XRTranslate.exe'
    [IO.File]::WriteAllText((Join-Path $work 'release-manifest.json'), ($manifest | ConvertTo-Json -Depth 100), $utf8NoBom)
    $channel = @{ Setup = 'installer'; Msix = 'store'; Steam = 'steam' }[$Format]
    [IO.File]::WriteAllText((Join-Path $work 'distribution.json'), (ConvertTo-Json $channel), $utf8NoBom)
    $files = [Collections.Generic.List[object]]::new()
    foreach ($file in Get-ChildItem -LiteralPath $packageRoot -Recurse -File) {
        $relative = $file.FullName.Substring($packageRootPrefix.Length)
        if ($relative -in @('release-manifest.json', 'distribution.json')) { continue }
        if ($relative -eq $entrypoint) { $relative = 'XRTranslate.exe' }
        $files.Add(@{ Source = $file.FullName; Destination = $relative })
    }
    foreach ($name in 'release-manifest.json', 'distribution.json') {
        $files.Add(@{ Source = Join-Path $work $name; Destination = $name })
    }

    switch ($Format) {
        Setup {
            if (-not $Iscc) {
                $compilerDirectory = Join-Path $sourceRoot 'target/tools/inno-setup-7.1.1'
                $Iscc = Join-Path $compilerDirectory 'ISCC.exe'
                Expand-Archive -LiteralPath (Join-Path $sourceRoot 'third_party/inno-setup/inno-setup-7.1.1.zip') -DestinationPath $compilerDirectory -Force
            }
            $issLines = [Collections.Generic.List[string]]::new()
            foreach ($entry in $files) {
                $directory = [IO.Path]::GetDirectoryName($entry.Destination)
                $destination = '{app}' + $(if ($directory) { "\$directory" })
                $check = if ($entry.Destination -eq 'distribution.json') { '; Check: UseSharedData' } else { '' }
                # Plugins and native DLLs may retain their upstream file version.
                $issLines.Add(('Source: "{0}"; DestDir: "{1}"; DestName: "{2}"; Flags: ignoreversion{3}' -f
                    $entry.Source, $destination, [IO.Path]::GetFileName($entry.Destination), $check))
            }
            foreach ($file in $offlineFiles) {
                $directory = [IO.Path]::GetDirectoryName($file.Destination)
                # Data belongs to the user, including when a portable copy is upgraded.
                $issLines.Add(('Source: "{0}"; DestDir: "{{code:OfflineDataDirectory}}\{1}"; DestName: "{2}"; Flags: ignoreversion uninsneveruninstall' -f
                    $file.Source, $directory, [IO.Path]::GetFileName($file.Destination)))
            }
            if ($Offline) {
                # Keep these bundled model choices on first launch; existing preferences win.
                $defaults = Join-Path $work 'rust-client-settings.json'
                [IO.File]::WriteAllText($defaults, '{"model_defaults_initialized":true}', $utf8NoBom)
                $issLines.Add(('Source: "{0}"; DestDir: "{{code:OfflineDataDirectory}}\runtime"; DestName: "rust-client-settings.json"; Flags: onlyifdoesntexist uninsneveruninstall' -f $defaults))
                if ($offlineUserConfigJson) {
                    $userCfg = Join-Path $work 'user-config.json'
                    [IO.File]::WriteAllText($userCfg, $offlineUserConfigJson, $utf8NoBom)
                    $issLines.Add(('Source: "{0}"; DestDir: "{{code:OfflineDataDirectory}}\runtime"; DestName: "user-config.json"; Flags: onlyifdoesntexist uninsneveruninstall' -f $userCfg))
                }
            }
            [IO.File]::WriteAllLines((Join-Path $work 'files.iss'), $issLines, $utf8NoBom)
            # The same package inventory also removes a pre-installer ZIP copy.
            # Writable storage stays in place, including downloaded models.
            $portableFiles = @($files.Destination | Where-Object {
                $_ -notmatch '^(runtime|models)\\' -and
                $_ -notin @('config.json', 'distribution.json', 'release-manifest.json')
            })
            [IO.File]::WriteAllLines((Join-Path $work 'portable-files.txt'), [string[]]$portableFiles, $utf8NoBom)
            $pluginLines = @($bundledPlugins | ForEach-Object {
                'Type: filesandordirs; Name: "{{app}}\plugins\{0}"' -f $_.Name
            })
            [IO.File]::WriteAllLines((Join-Path $work 'plugins.iss'), [string[]]$pluginLines, $utf8NoBom)
            $variant = if ($Offline) {
                if ($offlineOutputSuffix) { $offlineOutputSuffix } else { "-offline-$($OfflineRuntime.ToLowerInvariant())" }
            } else { '' }
            & $Iscc "/I$work" "/DInventoryFile=$(Join-Path $work 'portable-files.txt')" "/DPackageDir=$packageRoot" "/DAppVersion=$version" "/DOutputDir=$outputRoot" "/DOutputName=XRTranslate-v$version-win-x64$variant-setup" (Join-Path $sourceRoot 'scripts\packaging\windows\setup.iss')
            if ($LASTEXITCODE -ne 0) { throw 'Windows setup compilation failed.' }
            if ($CompatibilityZip) {
                # Old clients already understand these two entrypoints. Their
                # downloaded helper hands off to Setup before changing any files.
                Add-Type -AssemblyName System.IO.Compression.FileSystem
                $bridge = New-Item -ItemType Directory -Path (Join-Path $work 'bridge')
                $setupName = "XRTranslate-v$version-win-x64-setup.exe"
                Copy-Item -LiteralPath (Join-Path $outputRoot $setupName) -Destination $bridge.FullName
                $bin = New-Item -ItemType Directory -Path (Join-Path $bridge.FullName 'bin')
                Copy-Item -LiteralPath (Join-Path $packageRoot 'bin/xrtranslate-updater.exe') -Destination $bin.FullName
                Get-ChildItem -LiteralPath (Join-Path $packageRoot 'bin') -Filter '*.dll' |
                    Copy-Item -Destination $bin.FullName
                $bridgeManifest = @{
                    layout_version = 4
                    python = $false
                    entrypoints = @{ client = $setupName; setup = $setupName; updater = 'bin/xrtranslate-updater.exe' }
                } | ConvertTo-Json -Depth 3
                [IO.File]::WriteAllText((Join-Path $bridge.FullName 'release-manifest.json'), $bridgeManifest, $utf8NoBom)
                $archive = Join-Path $outputRoot "XRTranslate-v$version-win-x64.zip"
                if (Test-Path -LiteralPath $archive) { Remove-Item -LiteralPath $archive }
                [IO.Compression.ZipFile]::CreateFromDirectory($bridge.FullName, $archive, [IO.Compression.CompressionLevel]::Optimal, $false)
                Write-Host "Compatibility ZIP ready: $archive"
            }
        }
        Msix {
            if (-not $MakeAppx) {
                $sdk = Get-ChildItem -Path "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\makeappx.exe" |
                    Sort-Object { [version]$_.Directory.Parent.Name } -Descending | Select-Object -First 1
                $MakeAppx = $sdk.FullName
            }
            if (-not $MakeAppx) { throw 'Install the Windows SDK, or pass -MakeAppx <makeappx.exe>.' }
            [xml]$xml = Get-Content -LiteralPath (Join-Path $sourceRoot 'scripts\packaging\windows\AppxManifest.xml') -Raw
            $xml.Package.Identity.SetAttribute('Name', $IdentityName)
            $xml.Package.Identity.SetAttribute('Publisher', $Publisher)
            $xml.Package.Identity.SetAttribute('Version', "$version.0")
            $xml.Package.Properties.PublisherDisplayName = $PublisherDisplayName
            $xml.Save((Join-Path $work 'AppxManifest.xml'))
            $files.Add(@{ Source = Join-Path $work 'AppxManifest.xml'; Destination = 'AppxManifest.xml' })
            Add-Type -AssemblyName System.Drawing
            $logo = [Drawing.Image]::FromFile((Join-Path $packageRoot 'resources\branding\xrtranslate-logo.png'))
            try {
                foreach ($asset in @(@('StoreLogo',50), @('Square44x44Logo',44), @('Square150x150Logo',150))) {
                    $bitmap = [Drawing.Bitmap]::new([int]$asset[1], [int]$asset[1])
                    $graphics = [Drawing.Graphics]::FromImage($bitmap)
                    try {
                        $graphics.Clear([Drawing.Color]::Transparent)
                        $graphics.InterpolationMode = [Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
                        $graphics.DrawImage($logo, 0, 0, $bitmap.Width, $bitmap.Height)
                        $path = Join-Path $work "$($asset[0]).png"
                        $bitmap.Save($path, [Drawing.Imaging.ImageFormat]::Png)
                        $files.Add(@{ Source = $path; Destination = "Assets\$($asset[0]).png" })
                    } finally { $graphics.Dispose(); $bitmap.Dispose() }
                }
            } finally { $logo.Dispose() }
            $mappingLines = @('[Files]') + @($files | ForEach-Object { '"{0}" "{1}"' -f $_.Source, $_.Destination })
            [IO.File]::WriteAllLines((Join-Path $work 'mapping.txt'), [string[]]$mappingLines, $utf8NoBom)
            & $MakeAppx pack /f (Join-Path $work 'mapping.txt') /p (Join-Path $outputRoot "XRTranslate-v$version-win-x64.msix") /o
            if ($LASTEXITCODE -ne 0) { throw 'MSIX validation or packaging failed.' }
        }
        Steam {
            $depot = Join-Path $outputRoot "XRTranslate-v$version-steam"
            if (Test-Path -LiteralPath $depot) { throw "Steam output already exists: $depot" }
            foreach ($file in $files) {
                $destination = Join-Path $depot "content\$($file.Destination)"
                New-Item -ItemType Directory -Path (Split-Path $destination -Parent) -Force | Out-Null
                Copy-Item -LiteralPath $file.Source -Destination $destination
            }
            . (Join-Path $PSScriptRoot 'steam-depot.ps1')
            New-SteamBuild -AppId $SteamAppId -DepotId $SteamDepotId `
                -ContentRoot (Join-Path $depot 'content') -OutputDirectory $depot
            Write-Host "Steam depot ready: $depot (launch XRTranslate.exe)"
        }
    }
} finally {
    $resolved = [IO.Path]::GetFullPath($work)
    $tempRoot = [IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd('\') + '\'
    if (-not $resolved.StartsWith($tempRoot, [StringComparison]::OrdinalIgnoreCase) -or
        (Get-Item -LiteralPath $resolved).Attributes.HasFlag([IO.FileAttributes]::ReparsePoint)) {
        throw 'Refusing to remove an unexpected staging directory.'
    }
    Remove-Item -LiteralPath $resolved -Recurse -Force
}
