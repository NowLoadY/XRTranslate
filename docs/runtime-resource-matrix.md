# 模型与运行时资源矩阵

本文是本地模型、用户设备能力和原生运行时之间的交付边界。模型清单以
`xrtranslate-assets` 为唯一事实源，运行时归档以 `config.json` 为唯一事实源；
界面、下载器和后端只消费这些声明，不再各自维护文件名或设备判断。

## 资源类别

| 类型 | 所有者 | 存储位置 | 交付方式 | 更新与校验 |
| --- | --- | --- | --- | --- |
| 模型包 | `xrtranslate-assets` | `models/<package>` | Windows/Linux 标准发布包按需下载；可选离线打包只复制所选的已校验模型包 | 每文件固定 revision、大小；支持 `models_directory` 自定义 |
| 推理引擎核心 | `xrtranslate-config` / release packager | `<runtime_root>/<engine>` 与 `bin/` | Windows/Linux 标准发布包内置 CPU ONNX 核心与 Sherpa CUDA C API；llama.cpp 与 CUDA ONNX provider 按需下载 | 固定版本、归档大小、必需文件集合；旧 `runtime_directory` 配置保留读取兼容 |
| 设备加速包 | `xrtranslate-config` | `<runtime_root>/cuda/<version>` 与 `<runtime_root>/cudnn/<major>` | 仅兼容 NVIDIA 设备按需下载 | CUDA ABI 与驱动能力匹配；llama.cpp 与 ONNX 复用 CUDA，ONNX 另消费匹配 major 的 cuDNN |
| 应用启动依赖 | `xrtranslate-config` / release packager | 应用根目录与 `bin/` | Windows 随包携带 VS 正式可分发 MSVC CRT，不能等应用启动后下载 | 共享必需/可选文件声明、PE x64 校验，发布清单记录每项大小；更新器随应用文件替换 |

所有网络传输统一经过 `xrtranslate-download`，因此模型和运行时共用断点续传、
代理、重试、进度、大小与 HTTP Range 校验。模型与 runtime installer 只传递中立的
`DownloadSource`；GitHub/Hugging Face 官方地址到镜像地址的转换由下载 crate 的
单一镜像路由负责。后端不下载资源，也不需要 Python 解释器。欢迎页统一自动配置运行环境，
不再提供手动选择目录的方案；设置页仅显示当前路径。Windows/Linux 默认发布包
不包含 TTS、ASR 或翻译大模型；其离线打包选项可显式加入已校验的 ASR/翻译
GGUF。标准打包流程不复制开发机的整个 `models/` 目录，缺少的模型由客户端按需下载。

模型包的传输上方只有一个桌面任务管理器。用户快速点击多个下载按钮或选择
“下载全部”时，请求按 `ModelAssetId` 去重并串行排队；同一时刻只有一个模型包或
runtime installer 持有传输任务。任务快照同时保存当前包/文件、当前包进度、整个
批次进度、排队列表和失败状态。欢迎页只显示一条批次进度，
卡片显示各自的安装、下载或排队状态。provider、欢迎页和
设置页不得另建下载线程或共享一个无资产身份的进度变量。

欢迎页的 `small`、`normal`、`big`、`ultra` 是显示分组。持久化配置始终写入
manifest 的稳定 `ModelAssetId`，不写档位；同一档位可列出多个模型。每个 provider、
功能、档位的默认候选由 manifest 的 `tier_default` 明确标记，新增候选不会因为
清单排序改变默认值。首次硬件推荐只应用一次，用户之后的手动选择会保留。
ASR、翻译与 TTS 模型切换入口只在欢迎流程；设置页保留 provider 参数和 TTS 声线选择。
可选音频处理资源由实时输入和媒体任务内的选择器按需安装，复用同一模型任务管理器。

## Provider 需求

桌面端默认优先使用符合要求的 GPU。GPU 模式按设备显存筛选模型，CPU 模式按操作系统报告的可用物理内存筛选。配置模型时可以手动选择 CPU，程序会保存选择。

| 功能 / provider | 模型资源 | 推理资源 | 设备要求 | 缺失时行为 |
| --- | --- | --- | --- | --- |
| ASR `qwen3-gguf` small | Qwen3-ASR 0.6B Q8_0 GGUF + mmproj，合计 1,019,141,728 B | llama.cpp server | CUDA / Vulkan / CPU，至少 3 GiB | 在欢迎页下载或修复 |
| ASR `qwen3-gguf` normal | Qwen3-ASR 1.7B Q4_K_M GGUF + mmproj，合计 1,924,209,664 B | llama.cpp server | CUDA / Vulkan / CPU，至少 7 GiB | 在欢迎页下载或修复 |
| ASR `fireredasr2-aed-onnx` | FireRedASR2-AED FP32 ONNX + FireRedPunc 8-bit ONNX，`models/FireRedASR2-AED-ONNX`，4,851,389,587 B | Sherpa-ONNX 2.0.1 CUDA C API + CPU ONNX 标点恢复，复用 ONNX CUDA 运行时 | Windows/Linux x64，NVIDIA 至少 7 GiB，支持普通话、粤语与英语 | 在欢迎页下载或修复 |
| 翻译 `hunyuan` small | Hy-MT2 1.8B imatrix Q2_K GGUF，777,483,264 B | 与 ASR 共用 llama.cpp | CUDA / Vulkan / CPU，至少 3 GiB | 在欢迎页下载或修复 |
| 翻译 `hunyuan` normal | Hy-MT2 1.8B Q4_K_M GGUF，1,133,080,448 B | 与 ASR 共用 llama.cpp | CUDA / Vulkan / CPU，至少 7 GiB | 在欢迎页下载或修复 |
| 翻译 `hunyuan` 大 | Hy-MT2 7B Q4 GGUF，4,624,648,896 B | 与 ASR 共用 llama.cpp | 同上 | 欢迎页下载/修复 |
| 翻译 `hy-mt3-1.8b-gguf` | Hy-MT3 1.8B Q4_K_M GGUF + Apache-2.0 许可，1,348,441,833 B | 与 ASR 共用 llama.cpp (`contextual`) | CUDA / Vulkan / CPU，至少 3 GiB，支持 100 种规范语种（覆盖上游全部 102 语种/文字变体） | 在欢迎页下载或修复 |
| 翻译 `hy-mt3-7b-gguf` | Hy-MT3 7B Q4_K_M GGUF + Apache-2.0 许可，5,145,540,905 B | 与 ASR 共用 llama.cpp (`contextual`) | CUDA / Vulkan / CPU，至少 7 GiB，支持 100 种规范语种（覆盖上游全部 102 语种/文字变体） | 在欢迎页下载或修复 |
| 翻译 `plamo-3-translate-2b-gguf` | PLaMo-3-Translate 2B Q4_K_M GGUF + PLaMo Community License，1,807,217,625 B | 与 ASR 共用 llama.cpp (`plamo3`，附 `--jinja --no-prefill-assistant`，要求 `minimum_llama_cpp_build >= b11500`) | CUDA / Vulkan / CPU，至少 3 GiB，支持 34 种内置语种（上游 53 语种，日英/多语强项） | 在欢迎页下载或修复；旧版 llama.cpp 自动触发升级并清理旧依赖 |
| 翻译 `plamo-3-translate-8b-gguf` | PLaMo-3-Translate 8B Q4_K_M GGUF + PLaMo Community License，5,280,460,313 B | 与 ASR 共用 llama.cpp (`plamo3`，附 `--jinja --no-prefill-assistant`，要求 `minimum_llama_cpp_build >= b11500`) | CUDA / Vulkan / CPU，至少 7 GiB，支持 34 种内置语种（上游 53 语种，日英/多语强项） | 在欢迎页下载或修复；旧版 llama.cpp 自动触发升级并清理旧依赖 |
| TTS `audio8` | Audio8 FP16 ONNX 完整包，2,171,728,005 B | ONNX Runtime 1.28 | NVIDIA >= 7 GiB；Auto/CUDA，失败即拒绝，不回退 CPU | TTS 是可选功能，可跳过；启用时下载/修复 |
| TTS `openvoice` | 可组合语言包：一个 English 变体（v3 EN-Newest，或 v2 五口音）加 Chinese `ZH_MIX_EN` 包；每个包的实时大小来自 manifest | ONNX Runtime 1.28；每个语言包包含 BERT/Melo/converter/reference encoder 四 session | NVIDIA >= 7 GiB；强制 CUDA，任一包/任一 session 失败则 provider 整体未就绪 | TTS 可跳过；最终输出 22,050 Hz；v2 的 US/UK/India/AU/default 是同一包内 preset，不重复下载；只为已激活且支持目标语种的包生成任务 |
| 远程 OpenAI ASR/翻译 | 无本地模型 | HTTPS + API key | 不需要本地 GPU runtime | 缺 API key 时给出配置诊断，不触发模型下载 |
| Silero VAD | release 内固定 ONNX，2,327,524 B | CPU ONNX core | CPU，实时小模型不加载 CUDA provider | release 预检失败则拒绝打包 |
| ERes2NetV2 说话人识别 | release 内固定 ONNX，71,964,309 B | CPU ONNX core | CPU | 同上 |
| GTCRN 降噪 | 源码启动和 Windows、Linux、Android 发布包均内置模型及许可，离线准备到配置的模型目录 | CPU | CPU | 翻译中枢默认启用；可关闭，内置资源不提供删除入口，无需下载 |
| 媒体人声分离 | 可选 `uvr-mdxnet-9482-onnx`，模型文件 29,704,738 B；完整资源以 manifest 为准 | CPU ONNX core | CPU | 仅有限媒体任务可选；启用时按需下载，未就绪不启动该媒体任务；不作为实时翻译的启动依赖 |

## 设备到下载计划

Windows 与 Linux 共享统一的运行时规划、归档版本契约（llama.cpp 固定主版本 `b12887`、ONNX Runtime 1.28.2、cuDNN 9、收据校验与旧版本自动清理），仅在操作系统动态库文件名与上游 CUDA 发行号边界分化（Windows 提供 CUDA 12.4 / 13.1 / 13.3 / 13.4 / 13.5，Linux x86_64 提供覆盖 Turing 至 Blackwell 的 CUDA 12.8）。模型清单通过可选字段 `minimum_llama_cpp_build` 声明最低所需 llama.cpp 构建号（例如 PLaMo-3 声明 `11500`）：老用户升级应用后，若当前模型不要求更高版本，会直接保留现有可用运行时（含旧版 `b10333` 及对应 CUDA 目录），不强制重下；若已选或新选模型要求更高版本，启动自检或欢迎流程会自动在下载页提示仅更新受影响的运行时槽位，原子替换后自动清理被取代的备份目录、旧 staging 与旧 CUDA/ONNX/cuDNN 子目录。

| 用户设备 | ONNX 计划 | llama.cpp 计划 | 额外下载 |
| --- | --- | --- | --- |
| 无可用 GPU，或已手动选择 CPU | CPU ONNX 模型使用 CPU core | 按可用系统内存选择 GGUF 模型，以零 GPU 层运行 | 按需下载 CPU 运行时和所选模型 |
| 可用 Vulkan GPU，报告显存至少 1 GiB | CPU ONNX 模型使用 CPU core | 按 GPU 报告的显存和各模型门槛选择 | 按需下载 Vulkan 运行时和所选模型 |
| NVIDIA GPU，报告显存 3 至 < 7 GiB | 按实际启用的功能选择；TTS 仍需 7 GiB | 首次欢迎流程默认 small ASR + small 翻译，normal/big 按各自门槛禁用 | 模型与运行时照常按需下载 |
| NVIDIA GPU，报告显存 >= 7 GiB | 按实际启用的功能选择 | 首次欢迎流程保持 normal ASR + normal 翻译默认值 | 可手动选择其他满足门槛的模型 |
| NVIDIA + 驱动支持 CUDA 12 | ORT 1.28.2 CUDA12 同源核心/provider + cuDNN 9 CUDA12 | Windows: CUDA 12.4 (`b12887`)；Linux: CUDA 12.8 (`b12887`) | 共享 CUDA 包只下载一次；另下载匹配的 cuDNN12 |
| NVIDIA + 驱动/GPU 支持 CUDA 13 (Windows) | ORT 1.28.2 CUDA13 同源核心/provider + cuDNN 9 CUDA13 | 优先满足 `minimum_llama_cpp_build` 的最新构建与 CUDA 版本（13.5 `b12887` > 13.4 `b12000` > 12.4 `b12887` > 13.3 `b10333` > 13.1 `b8913`）；已有兼容安装且满足最低构建时直接复用 | 匹配版本的共享 CUDA 包只下载一次；另下载匹配的 cuDNN13（或 CUDA 12 对应包） |
| NVIDIA Blackwell (50 系, CC 12.0+) | Windows: ORT 1.28.2 CUDA13；Linux: ORT 1.28.2 CUDA12 | Windows 选 CUDA 13.5 (`b12887`) / 13.4 (`b12000`) / 13.3 (`b10333`) / 13.1 (`b8913`)；Linux 选 CUDA 12.8 (`b12887`) | 最低 CUDA 12.8，绝不选 12.4；选用要求 `b11500+` 模型时若驱动仅支持 CUDA 13.1/13.3，则明确提示通过 NVIDIA App 升级至 CUDA 13.4+ 驱动 |
| NVIDIA 存在但无完整兼容归档 | 小型内置 ONNX 仍使用 CPU core | 大型本地模型不可用 | 计划失败并显示明确的驱动/归档修复原因 |

标准发布包内置独立 CPU ONNX 核心（Windows `onnxruntime.dll` 16,277,856 B，Linux `libonnxruntime.so.1.28.0` 24,268,848 B），由 packager 校验文件类型和大小；源码或缺失恢复场景回退至 1.28.2 CPU 归档（Windows 5,936,487 B，Linux 9,307,967 B）或直接复用本地已安装的 1.28.2 CUDA 核心。
CUDA ONNX 1.28.2 provider 归档（Windows CUDA12 597,231,017 B / CUDA13 480,541,871 B；Linux CUDA12 423,749,731 B）与 cuDNN 9 归档（Windows CUDA12 634,960,681 B / CUDA13 349,802,474 B；Linux CUDA12 647,833,391 B）在 ASR 或 TTS 请求 CUDA ONNX 时按需下载。共享 CUDA 归档按所选版本使用资源并集去重，不会因同时启用 llama.cpp 与 ONNX CUDA 下载两次；cuDNN 是 ONNX 独立依赖，不放入共享 CUDA 目录。每个受管目录通过 `.xrtranslate-archive.json` 记录归档版本收据，升级时仅替换发生变更的槽位并自动清理旧版本目录与临时 staging。

### TTS 包选择语义

- `model_assets` 是 provider 范围内有序的已激活包列表；`model_asset` 只保留为旧版
  单选配置兼容别名。
- 不同包声明互补语种时可以组合，例如 OpenVoice English 与 Chinese。
- 两个包声明相同语种时是替换变体，例如 OpenVoice English v2 与 v3，不能同时
  激活。
- `voice_presets` 只描述包内已经存在的说话人或口音。OpenVoice v2 的 US/UK 等
  选择不会增加下载字节；Chinese 使用自己的语言包和默认中文 base speaker。
- TTS worker 根据翻译结果的目标语种选择已准备好的包。模型已安装但未激活，或
  已激活但 manifest 不声明该语种时，都不会收到生成任务。

## ONNX 与 Runtime 目录隔离与兼容性迁移

Windows 下 CUDA ONNX 运行时按版本独立子目录存放，避免多版本或 CPU/GPU 混用导致 ABI 冲突：

```text
runtime/onnxruntime/
├─ cpu/
│  └─ onnxruntime.dll
├─ cuda-12/
│  ├─ onnxruntime.dll
│  ├─ onnxruntime_providers_shared.dll
│  └─ onnxruntime_providers_cuda.dll
└─ cuda-13/
   ├─ onnxruntime.dll
   ├─ onnxruntime_providers_shared.dll
   └─ onnxruntime_providers_cuda.dll

runtime/cuda/
├─ 12.4/
│  ├─ cudart64_12.dll
│  ├─ cublasLt64_12.dll
│  └─ cublas64_12.dll
├─ 13.1/
│  ├─ cudart64_13.dll
│  ├─ cublasLt64_13.dll
│  └─ cublas64_13.dll
├─ 13.3/
│  ├─ cudart64_13.dll
│  ├─ cublasLt64_13.dll
│  └─ cublas64_13.dll
├─ 13.4/
│  ├─ cudart64_13.dll
│  ├─ cublasLt64_13.dll
│  └─ cublas64_13.dll
└─ 13.5/
   ├─ cudart64_13.dll
   ├─ cublasLt64_13.dll
   └─ cublas64_13.dll

runtime/cudnn/
├─ 12/
│  ├─ cudnn64_9.dll
│  ├─ cudnn_graph64_9.dll
│  └─ ...其余声明的 cuDNN 9 DLL
└─ 13/
   ├─ cudnn64_9.dll
   ├─ cudnn_graph64_9.dll
   └─ ...其余声明的 cuDNN 9 DLL
```

### 存量运行时自动迁移
客户端启动时会自动执行 `migrate_legacy_runtime_layout`：
- 检测旧版平铺在 `runtime/llama.cpp/` 下的 DLL 并依据文件名后缀（`_13` 或 `_12`）迁移至 `runtime/cuda/13.3/` 或 `runtime/cuda/12.4/`；
- 检测旧版平铺在 `runtime/onnxruntime/` 根目录下的 DLL 并安全归档迁移至 `runtime/onnxruntime/cuda-13/`，无需用户重新下载。

桌面端运行时规划在后台优先修复缺失的 CPU 核心：若配置声明的 CUDA 目录中已有
与受支持配置声明相符且大小一致的独立核心（Windows `onnxruntime.dll` / Linux `libonnxruntime.so`），将其复制至
`onnxruntime/cpu/`。保留 CUDA 原件、选择清单和已存在的 CPU 核心，遵循自定义
`runtime_directory`。OCR 独立加载 CPU 目录；后端继续按清单加载 CUDA 核心，
两者都能创建 CPU session，无需为同一核心重复下载归档。

首次安装选中同一官方来源的 CUDA 归档时，也由该归档提供 CPU 核心，解压后校验
并复制；复用仅适用于默认受支持的 CPU 归档声明。其他版本、损坏的本地核心或
自定义 CPU 归档仍使用配置声明的 CPU 下载。
界面按钮显示“下载缺失资源”，具体资源及大小以缺失列表为准；仅修复运行时清单
时显示“配置运行环境”，不把整个计划的 CUDA 版本当成本次下载的资源名。

## 启动资源校验与 6 步向导系统

1. **启动自检机制**：程序每次启动都会在后台规划运行时并执行本地核心恢复，不依赖
   `first_run`。已完成设置的用户按具体任务检查资源，音频资源缺失不会阻止独立的文本翻译。向导完成前统一检查选定模型、API Key 和运行时是否就绪。
2. **向导 6 步骤流程（非欢迎页顶部跨页面驻留计算资源剩余指示条与所选语言摘要）**：
   - **Step 1: Welcome**：欢迎页与核心特性介绍（三列卡片：Audio Input, Recognition & Translation, VRChat OSC）；
   - **Step 2: Languages**：选择想要听懂的语音语言（支持多选）与目标翻译语言，供后续页面智能排序推荐；
   - **Step 3: Speech recognition**：独立配置本地/在线 ASR 服务与模型，按所选语言识别准确率与硬件支持直观排序推荐；
   - **Step 4: Translation model**：独立配置本地/在线翻译服务与模型，结合所选语言覆盖与剩余计算资源容量排序推荐；
   - **Step 5: Optional features**：选择可选 Agent、语音克隆/TTS、OCR 及插件模型，或跳过；
   - **Step 6: Download**：集中列出所需模型包和推理 runtime，显示每项传输/安装大小并通过统一队列下载、修复或继续。

完成向导时停止旧会话并使后端失效，下一次任务按新配置重新启动。因此从 CPU
音频组件切换到 CUDA TTS 时，不会在同一旧进程中尝试替换已经加载的 ONNX 核心。
仅安装 ONNX 时只报告运行时准备完成，不把 `native-runtime.json` 当作 llama 可执行文件。

### 开发与 Windows 发布边界

- 本机个人设置放在 `runtime/user-config.json`；根目录 `config.json` 是可发行的
  资源目录。Windows 发布脚本要求它与当前提交一致，避免工作区个人设置进入发布包。
- 发布包自带基础音频资源和语音降噪，媒体人声分离按需下载。语音降噪仍可单独关闭、删除和重新下载。大模型和 GPU 加速资源按配置下载。
- 发布脚本补齐 ONNX 许可时，也通过 `xrtranslate-download` 获取配置声明的同源归档，
  校验完整归档后只提取许可文件；不另建 HTTP 下载实现，也不依赖归档列表的排序。
- Windows 客户端和 ONNX 核心依赖 MSVC CRT。发布脚本从 Visual Studio 的 x64
  可分发目录发现这些 DLL，或接受显式 `-VcRuntimeDirectory`；packager 拒绝缺少
  必需项或非 x64 的输入，并把发行 CRT 放在根目录和 `bin/`，覆盖客户端、后端、
  安装器和更新器的加载位置，不依赖用户已经安装开发工具。此方式遵循
  [Microsoft 的应用本地部署说明](https://learn.microsoft.com/en-us/cpp/windows/redistributing-visual-cpp-files?view=msvc-170#install-individual-redistributable-files)，
  只使用可分发目录中的文件，不复制 `System32` 的系统 DLL。
- 新发布包不携带开发机的 CUDA 选择清单、个人配置、录音或克隆数据。首次启动无
  清单时，后端使用随包 CPU 核心；启用 CUDA TTS 后消费安装器生成的完整清单。
- 更新器保留可变 `runtime` 数据，但单独更新随包的 CPU 核心；该文件参与备份与
  失败回滚。用户自定义运行时目录由运行时规划器管理，更新器不覆盖外部目录。
- `scripts\build-windows-release.ps1 -ValidateOnly` 只检查已存在的发布输入，不构建二进制、不下载
  资源，也不写入发布目录。开发阶段可直接用 debug packager 的 `--check` 做相同预检。

## 生命周期与诊断

1. 配置层把当前 ASR、翻译、TTS provider 转成 `RuntimeRequirements`。
2. 客户端探测主 NVIDIA 设备、显存、驱动与 compute capability；显存至少
   当前选中模型的最高显存门槛后才计算资源并集和缺失字节；small 起点为 3 GiB，
   normal 和现有 TTS 包仍为 7 GiB。
3. 用户触发统一下载任务；下载完成后校验、只提取声明文件并原子替换目录。
4. `runtime/native-runtime.json` 发布 llama 与 ONNX 的独立 backend、CUDA ABI、
   ONNX core、provider 目录、CUDA/cuDNN 目录和预加载顺序。
5. 后端在任何 ONNX API 之前消费该清单。每个 TTS provider 的所有已激活语言包
   和每个包的 session group 必须同时成功使用 CUDA，否则 provider 整体失败；
   会话就绪事件报告实际 backend，而不是 UI 偏好。
6. 设置变更采用 last-write-wins：当前不可变下载可完成，随后重新规划并复用已校验资源。

UI 只显示 `计划 CUDA 13/12`、下载/修复进度、以及后端确认后的
`实际 CUDA 13/12`。无合格 NVIDIA、CUDA 闭包不完整和损坏文件都必须显示明确原因。

模型启动失败会保留原始错误。Windows 内存分配失败还显示系统提交内存用量；
即使显存充足，固定过小的分页文件也可能导致 CUDA 分配失败。
可改用系统管理的分页文件；若当前提交上限未增长，重启 Windows 后再试。

### AMD llama.cpp runtime

The same `config.json` runtime catalogue includes pinned Windows and Linux x64
Vulkan archives (`b12887`), with expected download sizes and explicit extracted files.
`LlamaGpu` model cards can use NVIDIA CUDA or AMD Vulkan 1.2 with 16-bit storage
and enough device-local memory. No ROCm SDK, separate downloader, CUDA runtime
or cuDNN download is needed for the Vulkan path. Current ONNX TTS cards retain
their `NvidiaCuda` requirement. The driver remains a system prerequisite.
