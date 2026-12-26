# MacinRemix-Atmos-Core

离线全景声对象重混工具 · Rust 2024 · MSRV 1.98 · `unsafe` 禁用 · 配方逐字节重放

## 这是什么

MacinRemix-Atmos-Core 把一首立体声歌曲重混为基于对象的空间音频，交付 48 kHz、24 位的 Standard BW64 ADM。
命令行程序叫 `mremix`，覆盖源体检、多后端分轨、对象编排、DSP 与独立 LFE、母带、渲染和质检。

每条编辑命令读取一份场景 JSON，写出一份新的场景 JSON。任何一步都可以试听、测量或退回。成品通过独立 QC 后导出配方，
之后可从冻结的 PCM 离线重放，得到逐字节相同的 ADM。

本项目**不是**一键上混工具：声部选择、空间位置和处理参数由使用者或 Agent 决定。它也**不会**把个人 HRTF、耳机校正或
头部追踪写进 ADM。分轨模型、个人监听资源和音乐都保存在仓库外。

本项目与 Dolby Laboratories、Apple Inc. 不存在隶属、赞助或认可关系。Dolby Atmos、Apple 等是其各自权利人的商标，
文中名称仅用于兼容性说明。

## 特性

- **源体检与修复**：测量响度、真峰值和缺陷证据，有确认证据才执行[去削波](docs/CLI.md#亚满刻度检测与去削波)、去直流或次声高通
- **锁定模型分轨**：72 个分轨模型、3 个 [Apollo 单轨修复模型](docs/CLI.md#apollo-单轨修复)和 2 个曲式组件，按 SHA-256 校验
- **加法守恒的分解**：多声部 Wiener 与 [HPSS 双分辨率分解](docs/CLI.md#hpss-双分辨率联合分解)，对象与前方残差相加的重构误差小于 10⁻⁶
- **对象提取与声像恢复**：[按起音时差提取](docs/CLI.md#空间线索与对象提取)、[单对象声像恢复](docs/CLI.md#从立体声恢复单对象声像)和[按时频声像拆分](docs/CLI.md#按时频声像拆成多个对象)
- **混音 DSP**：[EQ 与动态](docs/CLI.md#eq-与动态处理)、[处理后侧链](docs/CLI.md#处理后侧链)、[频谱处理](docs/CLI.md#进阶混音与频谱处理)、[段落级自动化](docs/CLI.md#段落级参数自动化)，自动补偿延迟
- **空间效果与独立低频**：[延迟、混响与尾音](docs/CLI.md#空间效果与尾音)，以及 LFE 的[分频、对齐和限幅](docs/CLI.md#低频分频和相位)
- **渲染感知母带**：[共享限幅](docs/CLI.md#渲染感知共享限幅)按四路渲染的实测峰值工作，并可[定位过峰](docs/CLI.md#过峰定位)
- **独立 QC**：从冻结资料重建并复测交付文件，检查[时间线、折混与等响](docs/CLI.md#时间线折混与等响比较)，可选 APAC、对象聚类和 AC-4 编解码回测，AC-4 需[自备编码适配器](docs/CLI.md#外部工具)
- **重放与归档**：v2 配方绑定素材、处理和执行版本的摘要，归档包解压后即可重放

## 快速开始

### 前置条件

| 用途 | 需要 |
|---|---|
| 构建 `mremix` | Rust 1.98（见 `rust-toolchain.toml`） |
| 源体检与响度测量 | [MacinMeter](https://github.com/SakuzyPeng/MacinMeter-DynamicRange-Tool) 的 `mdrmeter` |
| 分轨与 Apollo 修复 | Python 3.12，按[设备与依赖](docs/MODELS.md#设备选择)安装 MLX 或 PyTorch。支持 CUDA、ROCm、MPS 和显式 CPU。也可[导入其他工具的分轨](docs/CLI.md#3-冻结与分解) |
| 内置曲式分析与重采样 | Harmonix 使用 [MLX 依赖锁](tools/mremix-triage/requirements-macos-arm64.txt)。显式工作源转换和异率 IR 导入使用 NumPy、SoundFile 和 soxr，交付转换由 Rust 完成 |
| 预览、编译与 QC | [MacinRender ADM Core](https://github.com/SakuzyPeng/MacinRender-ADM-Core) 的 `mradm`、[MacinFormat](https://github.com/SakuzyPeng/MacinFormat-ADM-Core) 的 `mfadm`，以及参考房间和 HRTF 资源 |
| 重放 v2 配方 | `mremix`、配方、冻结清单和引用的素材。逐字节一致要求相同的数值环境 |

### 构建与自检

```sh
cargo build --release --locked
export PATH="$PWD/target/release:$PATH"
export MREMIX_WORK_DIR=/path/to/work        # 必须已存在
export MREMIX_MODEL_DIR=/path/to/models     # 必须已存在
export MREMIX_PYTHON=/path/to/venv/bin/python
mremix doctor --json
```

`doctor` 列出缺少的工具和模型。环境变量和监听资源见[本机构建](docs/CLI.md#本机构建)，工具来源见[外部工具](docs/CLI.md#外部工具)，
Python 环境与模型的准备方法见[模型文档](docs/MODELS.md)。

## 工程采样率

44.1 和 48 kHz 工作源可直接进入 `prepare`。工程沿用工作源采样率，同率模型跳过重采样。其他采样率请先用 `mremix resample input.wav --rate 44100 -o source.wav` 或选择 `--rate 48000`。外部分轨需同率、等长并从同一时间点开始。卷积 IR 在导入时按需转换。

44.1 kHz 工程在混音完成后、母带削峰和限幅前生成 48 kHz 交付副本。监听和离线重放复用同一转换算法。原生 48 kHz 工程直接进入原有母带流程。详见[采样率与时间轴](docs/CLI.md#采样率与时间轴)。

## 基础用法

以下是从立体声到配方的最短流程，输入为 44.1 或 48 kHz 双声道 WAV。每一步都写到新路径，已有文件不会被覆盖。

分轨和 Apollo 默认 `--device auto`，**不自动回退到 CPU**。无可用加速器时，显式指定 `--device cpu`，或用 `--allow-cpu-fallback` 授权本次自动选择 CPU。可用 `mremix models test vocals --device cuda --offline` 验证指定设备。CUDA 和 ROCm 尚未在本项目的实机上验证。

**准备、分轨与冻结**：

下例用 MLX 生成曲式。其他平台可用 [`structure --from-json`](docs/CLI.md#外部曲式导入) 导入秒制标注。若不需要拍点和段落，可跳过 `structure`、去掉冻结时的 `--structure`，后续移动改用 `--at`，试听用 `--start` 和 `--end`。


```sh
mremix scan source.wav -o scan.json
mremix prepare source.wav --scan scan.json -o prepared
mremix structure prepared/clean_source.wav -o structure.json
mremix triage --prepared prepared/prepared.json --models six_stem -o band
mremix stems list band --json
mremix stems freeze prepared band --structure structure.json \
  --select six_stem_vocals,six_stem_guitar,six_stem_bass,six_stem_drums -o frozen
```

**编排与试听**：段落名取自 `structure.json`，请替换 `chorus_1`。

```sh
mremix scene init frozen/stems_manifest.json -o scene.json
mremix object move scene.json --object six_stem_guitar --section chorus_1 \
  --left-xyz=-0.95,0.45,0.55 --right-xyz=0.95,0.45,0.55 \
  --ramp-frames-512 32 -o mix.json
mremix preview mix.json --section chorus_1 --renderer room-binaural \
  --hrtf-from macindecode -o chorus.wav
```

**编译、质检与导出配方**：

```sh
mremix compile mix.json -o master.adm.wav --report build.json
mremix qc master.adm.wav --build-report build.json -o qc.json
mremix recipe export master.adm.wav --build-report build.json --qc-report qc.json -o recipe.json
```

定稿时可给 `compile` 加 `--probe-report initial.json`，同时保存独立预检格式的初始测量和增益。默认按资源调度独立任务，`--jobs 1` 可切回串行。详见[母带和 QC](docs/CLI.md#6-母带和-qc)及[计时与性能对照](docs/DEVELOPMENT.md#分阶段计时)。

**离线重放**：

```sh
mremix recipe validate recipe.json
mremix run recipe.json --offline -o rebuilt.adm.wav
```

退出码 `0` 表示执行成功，`1` 表示复测违反工程硬条件，`2` 表示输入、资源或执行条件有误。`compile` 成功后仍需通过 `qc`。
DSP、LFE、母带和归档命令见 [CLI 使用手册](docs/CLI.md)。

## 数据流

```text
立体声歌曲
    → 源体检与按证据修复（scan / prepare）
    → 分轨与可选曲式（triage / separate / structure）
    → 冻结 PCM 与清单（stems freeze）
    → 联合分解：对象 + 前方立体声残差
    → 场景编辑：位置、自动化、DSP、Aux、LFE
    → 按需将混音和对象轨迹一起转到 48 kHz
    → 母带与四路渲染探测（compile）→ 48 kHz BW64 ADM
    → 独立 QC → v2 配方 → 离线重放 / 归档
```

## 项目结构

| 组件 | 职责 |
|---|---|
| `crates/cli` | `mremix` 命令行：源处理、分轨调度、场景编辑、试听、配方与归档 |
| `crates/spec` | 场景、路由、空间与冻结清单的数据结构和校验 |
| `crates/io` | PCM 读写、哈希、独占输出、外部工具查找与调用 |
| `crates/analysis` | 响度、真峰值、频谱、声像、折混和时间线测量 |
| `crates/dsp` | 分解、对象提取、去削波、EQ、动态、混响和分频等算法 |
| `crates/engine` | 混音与 Aux 执行，ADM 写出 |
| `crates/render` | 调用外部渲染器，管理房间与 HRTF 监听资源 |
| `crates/qc` | 母带增益与限幅、编译、独立复测和编解码回测 |
| `tools/mremix-triage` | 模型锁、校验与 MLX / PyTorch 推理入口 |
| `tools/validation` | 验证脚本与[历史 M0 重放工具](docs/LEGACY_M0.md) |
| `.agents/skills/mremix` | 供 Agent 使用的重混工作流与辅助脚本 |

## 当前进度

| 阶段 | 状态 | 摘要 |
|---|---|---|
| P0 | ✅ | 渲染感知限幅、过峰定位、核心 DSP 升级、自动延迟补偿 |
| P1 | ✅ | 进阶混音、空间效果、低频管理、时间线与折混检查、等响试听 |
| P2 | 🚧 部分交付 | 已有亚满刻度检测、AR 去削波、Apollo 单轨修复、HPSS 分解和受限并行。DSEE 带宽恢复、轨迹原语等尚未实现 |

后续规格见[增强设计文档](docs/ENHANCEMENT_DESIGN.md)。

## 设计原则

1. 同一数值环境下，相同的冻结素材和配方必须重放出相同的字节。
2. 源修复须有扫描证据并由调用方显式开启，渲染和编译不会悄悄加入处理。
3. 输出独占创建，已有路径一律拒绝覆盖。
4. 新算法通过显式选项启用，旧场景和旧配方保持原有结果。
5. QC 独立于编译，读取实际交付文件重新测量。
6. 模型权重、个人 HRTF、音乐和第三方资源不进入仓库。

## 文档

| 文档 | 说明 |
|---|---|
| [CLI 使用手册](docs/CLI.md) | 命令速查、环境配置、分步工作流、文件与退出码约定 |
| [全景声重混与空间化实战经验](docs/REMIX_LESSONS.md) | 防硬中置坍缩、360° 轨迹、编码聚类与多端验收 |
| [分轨模型与运行环境](docs/MODELS.md) | 模型用途、校验、来源与恢复 |
| [开发与回归测试](docs/DEVELOPMENT.md) | 检查命令、P0/P1 回归和历史兼容性验证 |
| [增强设计文档](docs/ENHANCEMENT_DESIGN.md) | 分期路线图与设计规格，包含尚未实现的内容 |
| [空间线索验证](docs/validation/spatial.md) | 用合成信号验证起音时差、对象提取与离线重放 |
| [M0 实验与历史重放](docs/LEGACY_M0.md) | 早期分解对照、多声部实验和旧配方重放 |

## 相关项目

| 项目 | 关系 |
|---|---|
| [MacinRender ADM Core](https://github.com/SakuzyPeng/MacinRender-ADM-Core) | 提供预览、编译探测和 QC 使用的渲染器 |
| [MacinFormat ADM Core](https://github.com/SakuzyPeng/MacinFormat-ADM-Core) | 提供 ADM 与 BW64 读写库 `macin-atmos`、`macin-bwf`，以及 QC 使用的 `mfadm` |
| [MacinDecode Spatial Player](https://github.com/SakuzyPeng/MacinDecode-Spatial-Player) | 提供 `--hrtf-from macindecode` 使用的个人 HRTF |
| [MacinMeter DR Tool](https://github.com/SakuzyPeng/MacinMeter-DynamicRange-Tool) | 提供动态范围测量工具 `mdrmeter` |
| [dsee-compat](https://github.com/SakuzyPeng/dsee-compat) | Apollo 单轨修复的后处理工具 |

## 许可证

本项目源码采用 [MIT License](LICENSE)。模型权重和外部工具遵循各自的许可证，部分模型禁止商用，见[模型许可](docs/MODELS.md#模型许可)。
