# mremix 使用手册

`mremix` 是离线对象重混工具。创作时，每个命令把当前结果交还给调用者。可独听、测量、改路由、换分离模型或回到前一步。成品通过验收后，再由 Agent 调用 `recipe export` 将实际生效的处理整理为可执行记录。

开发和回归测试见[开发文档](DEVELOPMENT.md)，模型校验与恢复见[模型文档](MODELS.md)。

## 目录

- [命令速查](#命令速查)
- [本机构建](#本机构建)
- [分步工作流](#分步工作流)
  - [1. 原曲与工作源](#1-原曲与工作源)
  - [2. 分层分轨](#2-分层分轨)
  - [3. 冻结与分解](#3-冻结与分解)
  - [4. 编排与检查](#4-编排与检查)
  - [5. DSP 和独立 LFE](#5-dsp-和独立-lfe)
  - [6. 母带和 QC](#6-母带和-qc)
  - [7. 最终配方、离线重放与归档](#7-最终配方离线重放与归档)
- [文件与进程约定](#文件与进程约定)

## 命令速查

用 `mremix <命令> --help` 查看全部选项。

| 阶段 | 命令 | 用途 |
|---|---|---|
| 环境 | `doctor`、`monitor info`、`models` | 检查工具与监听资源，管理锁定模型 |
| 工作源 | `scan`、`resample`、`prepare`、`structure` | 收集缺陷证据，准备 44.1 或 48 kHz 工作源，提取曲式 |
| 分轨 | `separate`、`triage`、`stems` | 分轨、修复、融合、校准和冻结声部 |
| 分解 | `decompose`、`residual` | 估计对象和前方立体声残差 |
| 编排 | `scene`、`object`、`route`、`automation` | 建立场景，设置位置、路由和自动化 |
| 处理 | `dsp`、`aux`、`lfe`、`master` | 对象与母线 DSP、空间效果、独立低频和母带 |
| 试听与测量 | `preview`、`render`、`meter`、`analyze`、`compare`、`inspect` | 渲染片段，测量并比较音频，读取状态 |
| 交付 | `spec validate`、`compile`、`qc` | 导出生效规格，写出 ADM，独立验收 |
| 重放与归档 | `recipe`、`run`（同 `replay`）、`verify`、`archive`、`clean` | 导出和重放配方，核验、打包、清理缓存 |

## 本机构建

使用 Rust 1.98。将下列路径换成自己的目录，工作目录和模型目录须预先存在。仓库不保存歌曲、权重或独立虚拟环境。

```sh
export CARGO_TARGET_DIR=/path/to/target
export MREMIX_WORK_DIR=/path/to/work
export MREMIX_MODEL_DIR=/path/to/models
export MREMIX_PYTHON="$MREMIX_WORK_DIR/.venv/bin/python"
export PATH="$CARGO_TARGET_DIR/release:$PATH"
cargo build --release --locked
cargo build --release --locked --manifest-path tools/validation/scene-writer/Cargo.toml
mremix doctor --json
mremix monitor info --hrtf-from macindecode --json
```

- 首个构建产出 `mremix`，第二个构建提供历史配方所需的 `mremix-scene`。原生 v2 配方重放需要 Rust 可执行文件、配方、冻结清单和引用的素材，包括启用卷积时的 IR。
- MLX 推理使用 [Python 3.12 依赖锁](../tools/mremix-triage/requirements-macos-arm64.txt)，PyTorch 推理使用 [Torch 依赖清单](../tools/mremix-triage/requirements-torch.txt)。FLAC 读取和显式转换使用 SoundFile 和 soxr。移动安装位置后，`MREMIX_TOOLS` 可指向本仓库的 `tools` 目录。
- 外部工具依次按环境变量、`mremix` 所在目录和 PATH 查找，来源与变量名见[外部工具](#外部工具)。
- 48 kHz 参考房间优先使用 `--room FILE`，其次使用 `MREMIX_ROOM`。两者都未设置时，若 `mradm` 位于 MacinRender 工程的 `build/release`、`build/rust/release`、`rust/target/release` 或相应的 debug 目录，会自动读取工程下的 `resources/rooms/reference-7x6x3.2-corrected-v1/room.json`。单独安装 `mradm` 时请显式指定该文件。
- ROOM Exact 和 SAF 分别读取 MacinDecode Spatial Player 的多距离 HRIR 与单距 SOFA。也可以显式提供 `--room-hrir INDEX --sofa FILE`。离线输出不烘焙耳机校正、动态头部追踪或额外房间混响到 ADM。
- 工作根和模型根没有默认值，空值视为未设置。使用 `--work-dir DIR` 可覆盖 `MREMIX_WORK_DIR`。所选目录必须已存在。未指定模型根时，`doctor` 仍可检查工具，返回 `model_dir: null` 并将所有模型列为缺失。模型命令要求设置 `MREMIX_MODEL_DIR`。路径位于 `/Volumes/<卷名>` 时会检查该卷是否已挂载，不要在未挂载的卷路径下创建同名目录。

### 外部工具

| 工具 | 环境变量 | 用途 | 来源 |
|---|---|---|---|
| `mdrmeter` | `MREMIX_MDRMETER` | 源体检、DR 测量 | [MacinMeter](https://github.com/SakuzyPeng/MacinMeter-DynamicRange-Tool) |
| `mradm` | `MREMIX_MRADM` | 预览、编译和 QC 渲染，macOS 上还可用于 APAC 回测编码 | [MacinRender ADM Core](https://github.com/SakuzyPeng/MacinRender-ADM-Core) |
| `mfadm` | `MREMIX_MFADM` | QC | [MacinFormat ADM Core](https://github.com/SakuzyPeng/MacinFormat-ADM-Core) |
| `dsee-compat` | `MREMIX_DSEE_COMPAT` | Apollo 修复的后处理 | [dsee-compat](https://github.com/SakuzyPeng/dsee-compat) |
| `mapac` | `MREMIX_MAPAC` | 可选，APAC 回测解码 | [MacinDecode APAC Core](https://github.com/SakuzyPeng/MacinDecode-APAC-Core) |
| `cluster_master` | `MREMIX_CLUSTER_MASTER` | 可选，聚类与 AC-4 回测 | [MacinCluster Audio Core](https://github.com/SakuzyPeng/MacinCluster-Audio-Core) 的示例程序 |
| `macinac4` | `MREMIX_MACINAC4` | 可选，AC-4 回测解码，需启用音频解码 | [MacinDecode AC4 Core](https://github.com/SakuzyPeng/MacinDecode-AC4-Core) |
| `ac4_encoder` | `MREMIX_AC4_ENCODER` | 可选，AC-4 编码适配器 | 由使用者提供，接口见下文 |

编码回测按本机能力选择。只做四路 QC 时可省略 `--verify-codecs`，不影响 ADM 交付和离线重放。

- 装有 `cluster_master` 时可用 `--verify-codecs cluster` 检查聚类结果。
- APAC 编码依赖 macOS 的 AudioToolbox。先用 `mradm formats` 确认支持 APAC，再配合 `mapac` 运行 `--verify-codecs apac`。同时安装了聚类工具时可用 `--verify-codecs apac,cluster`。
- AC-4 回测需要 `cluster_master`、自备的编码适配器和能解码音频的 `macinac4`。不具备这些条件时可省略 `ac4`。
- 编码适配器按 `ac4_encoder INPUT.adm.wav OUTPUT.mp4` 调用，接收两个独立的路径参数。输入是聚类后的临时 ADM，适配器应保持输入不变，在指定的新路径写入包含 AC-4 音轨的 MP4，成功后返回 0。用 `MREMIX_AC4_ENCODER` 指定可执行文件路径，编码参数由适配器管理。适配器失败或输出缺失、为空时，QC 返回退出码 2。

## 分步工作流

下列示例在用户自选的新工程目录中运行。每条命令结束后先查看实际输出，再决定是否继续。文件名和声部 ID 按本次工程替换。目录及文件输出独占创建，已存在时拒绝覆盖。

### 采样率与时间轴

工程采样率跟随工作源，冻结清单记录 `sample_rate`。44.1 kHz 场景显式写入该字段，原有 48 kHz 场景继续省略，以保持场景和配方摘要。音频自动化、选段、LFE、延时及轨迹均使用工程帧。曲式、选段和编辑命令以秒输入的时间统一取最近工程帧，恰好半帧时向上取整。空间移动随后吸附到最近的 512 帧网格，恰好在两格中点时取前一格。

| 环节 | 44.1 kHz 工作源 | 48 kHz 工作源 |
|---|---|---|
| 预处理、冻结、分解、对象与母线 DSP、LFE | 44.1 kHz | 48 kHz |
| `run --until mix` 和 `--until lfe` | 44.1 kHz | 48 kHz |
| 监听和母带输入 | 按 160/147 转换 | 直接使用 |
| `--until master`、ADM 和四端 QC | 48 kHz | 48 kHz |

空间网格每格为 512 个工程帧。`--ramp-frames-512 8` 产生 4096 帧移动，在 44.1 kHz 下约 92.88 ms，在 48 kHz 下约 85.33 ms。主 ADM 只对起止端点分别按绝对位置换算并取最近帧，时长取两者之差。例如第 512 至 1024 工程帧映射到交付帧 557 至 1115，长度 558 帧。交付不再吸附到 512 帧网格。

混音完成后，原生 Rust 多相滤波器把对象轨和 LFE 一起转至交付采样率，再执行软削峰、限幅及量化。转换后的 LFE 重新应用指定数字静音区间。`build.json` 的 `mix.delivery` 和配方的 `processing.delivery` 记录转换版本和帧数。48 kHz 工程跳过此步。时间线和峰值归因报告使用对应输出的采样时钟。

`preview`、`render` 和场景 `analyze --timeline` 的 `--dry-run` 按 48 kHz 返回选段的绝对端点 `interval` 和选段长度 `frames`，不计渲染器额外尾音。场景轨迹也按对应时钟的绝对帧报告。普通场景分析及 LFE 独听沿用工程采样率。

直接试听 44.1 kHz 立体声 WAV 时，先在临时目录生成 48 kHz 副本。Triple Balance 需要完整的 7.1.2 声床，工具只写入其中的 L/R 通道，其他通道静音。输入电平需要衰减时在 `pre_gain_db` 中记录。原始工作源和冻结清单不变。

### 1. 原曲与工作源

```sh
mremix scan source.wav -o scan.json
mremix prepare source.wav --scan scan.json -o prepared
mremix structure prepared/clean_source.wav -o structure.json
```

`scan` 可直接分析其他采样率。44.1 或 48 kHz 立体声工作源均可跳过显式转换。需要更改采样率时用 `mremix resample input.flac --rate 44100 -o source.wav`，再用 `mremix scan source.wav --provenance source.provenance.json -o scan.json`。目标可选 44100、48000，省略时仍为 48000。冻结前用同一命令转换异率外部分轨，提前校正录音延迟。仅凭帧数不能证明时间原点一致。

源体检提供 LUFS、LRA、DR、4 倍真峰值（44.1/48 kHz）、分频带功率、声道和缺陷证据。原始真峰值超出 0 dBTP 不会单独触发去削波。

`prepare` 默认旁路。可使用 `--declip`、`--remove-dc`、`--highpass 20` 或 `--balance-db=-0.1,0.1`，也可单独传 `--spec prepare_spec.json`。各项处理须有对应的 confirmed 证据。左右校正须在 scan 中提供已对齐的 `--balance-reference`。配置中的 `evidence_ids` 使用 `declip`、`remove_dc`、`infrasonic` 和 `balance`。

启用 `--highpass 20` 时可加 `--highpass-order`，可选 `1`、`2`、`4` 或 `linear`。默认保持原一阶算法。二阶、四阶使用 Butterworth，线性相位使用 16385 抽头 FIR 并补偿算法延迟。截止范围 1–25 Hz。配置文件使用 `highpass_order` 和 `infrasonic_highpass_hz`。仅有阶数、未确认次声证据、同时提供配置文件和处理开关时会拒绝执行。

#### 亚满刻度检测与去削波

查看 `scan.json` 中的 `evidence.declip`。每个 `intervals` 元素为 `[声道, 起点, 终点]`，声道和帧从 0 开始，终点不包含在内。`max_run_samples` 是最长平顶帧数。两端缺少任一侧邻样本时不确认。

- `hard_fullscale` 沿用满刻度判据，绝对值在 0.99996 至 1 之间，至少连续 3 个相同样本且两侧更低。
- `sub_fullscale_limiter` 要求局部峰值至少 −3 dBFS、同极性连续至少 3 帧。按 PCM16 步长 1/32768 计，段内极差至多 2 步，两侧落差均须至少 4 步且达到极差的 4 倍。
- 两类并存时 `clip_type` 为 `mixed`，按 `interval_types` 与区间逐项对应。无证据时类型为空，`confirmed` 为 false。平顶形状不能证明录音经历了哪种处理，方波等合成音也可能符合判据。

```sh
mremix prepare source.wav --scan scan.json --declip-method ar --dry-run --json
mremix prepare source.wav --scan scan.json --declip-method ar -o repaired
# 非 48 kHz 削波源（如 44.1 kHz）：在原采样率网格先去削波/去直流，再显式以 soxr VHQ 升至 48 kHz
mremix scan input_44k1.wav -o scan_44k1.json
mremix prepare input_44k1.wav --scan scan_44k1.json --declip-method ar --resample -o repaired
```

`--declip` 默认使用三次 Hermite。`--declip-method hermite|ar` 本身就开启去削波。在版本 1 配置中可写 `{"schema_version":1,"declip_method":"ar","evidence_ids":["declip"]}`；对非 48 kHz 立体声输入可显式追加 `--resample`（或在配置中写 `"resample": true`），使去削波与去直流在原采样率网格上完成后再由 `soxr VHQ` 浮点重采样至 48 kHz，随后执行 48 kHz 次声高通等处理，避免先重采样产生的 Sinc 振铃破坏平顶检测与 AR 上下文。输入已是 48 kHz 时传 `--resample` 会被拒绝；44.1 kHz 输入不传该选项时原生处理，其他采样率需要显式转换。旧配置中的 `declip_precondition: true` 仍默认使用 Hermite，显式 false 与指定方法冲突。处理前会按源文件重测并核对证据。旧扫描报告只能授权其中已确认的满刻度区间。

AR 使用每侧至多 192 帧未削波样本，分别用 16 阶 Burg 预测后平滑交叉插值。上下文不足或结果不安全时尝试 Hermite。AR 和新增的亚满刻度修复均拒绝反相、低于平顶或高出局部平顶 3 dB 以上的候选，超过 512 帧或无安全解的区间保留原样。旧满刻度 Hermite 保留原算法。查看 `prepared.json` 中的 `applied.declip`、`declip_method`、`declip_ar.repaired`、`declip_ar.hermite_fallback` 和 `declip_skipped`。只启用去削波时，区间外样本保持不变。浮点工作源保留超过 0 dBFS 的重建峰值，试听或转定点前注意余量。

#### 外部曲式导入

`structure` 默认用已锁定的 MLX Harmonix 和 Demucs 权重，支持 `--device auto|mlx`。该组权重无法在 Torch 下直接加载。其他分析工具或手工标注可导出秒制 JSON，例如：

```json
{"bpm":120,"beats":[0,0.5,1,1.5],"downbeats":[0],"segments":[{"start":0,"end":2,"label":"intro"}]}
```

```sh
mremix structure prepared/clean_source.wav --from-json annotations.json -o structure.json
```

此入口支持 44.1 或 48 kHz 立体声 WAV，直接由 Rust 读取，不能同时指定 `--device`。至少提供一组非空的 `beats`、`downbeats` 或 `segments`。时间转成采样后，拍点必须递增且在文件内，段落必须有序且不重叠。同名段落依次编号为 `intro_1`、`intro_2` 等。可用 `source_sha256` 绑定工作源。结果记录工作源与标注文件摘要，可直接用于 `stems freeze --structure`。已有按采样计时的 mremix 曲式文件可直接冻结，无需再次导入。

### 2. 分层分轨

`separate`、`triage`、`stems restore` 与 `models test` 支持 `--device auto|mlx|cuda|rocm|mps|cpu`。默认自动选择加速器，无加速器时报错。只有显式指定 `--device cpu` 或为自动选择附加 `--allow-cpu-fallback` 才可用 CPU 推理。设备选择与回退标记见[模型文档](MODELS.md#设备选择)。分轨与修复命令的 `--dry-run` 校验设备、依赖和权重，不执行网络前向。

```sh
mremix models list --json
mremix models info vocals
mremix models verify --group all --offline
mremix models test vocals --offline
mremix separate prepared/clean_source.wav --model vocals -o voice
mremix stems analyze voice --stem vocals_vocals
mremix separate voice/vocals.wav --model lead_back -o layers
mremix triage --prepared prepared/prepared.json --models six_stem,drums -o band
mremix stems list layers --json
mremix stems list band --json
```

`models fetch NAME` 或 `models fetch --group extra` 只补齐指定文件，支持分段续传和哈希核对。模型组有 `base`、`extra`、`mega`、`restoration`、`pymss`、`all`。选择模型名或清单键均可。扩展清单绑定基础清单 SHA-256。对 `demix`，先查找共享 Torch checkpoint，再用受限加载器、固定配置和 MLX 重建并校验转换件。文件校验通过后，还需用 `models test` 验证实际推理。

`triage` 从左向右执行所选分支。已有 vocals 结果时，lead_back 和 dry_wet 使用其人声。已有 six_stem 时，drums 使用其鼓轨。其他模型直接读取输入，也可以用 `separate` 明确指定父轨。每个结果包含原始标签、模型与运行环境摘要、直接预测或互补差分、采样率和时间长度。按名称而非轨号选取输出。检查候选和残差的相关性、有效频带及串音，避免把带伴奏的差分轨当作纯和声。

#### Apollo 单轨修复

输入是已对齐的 44.1 或 48 kHz 双声道 WAV。人声可用 `apollo_vocals`，其他声部可试 `apollo_uni`，重度 MP3 伪影可试 `apollo_mp3`。三者只用于 `stems restore`。权重缺失时可显式执行 `mremix models fetch --group restoration`。后处理需要原生 `dsee-compat`，无需 Sony 固件。可用 `MREMIX_DSEE_COMPAT` 指定可执行文件，或将其放入 `mremix` 所在目录或 PATH，详见[外部工具](#外部工具)。

```sh
mremix models verify --group restoration --offline
mremix models test --group restoration --offline
mremix stems restore vocal.wav --model apollo_vocals --postprocess auto \
  --offline --report restoration.json -o restored.wav
mremix stems freeze prepared vocal=restored.wav -o restored-project
```

可先加 `--dry-run` 校验模型与工具是否存在。恢复分支使用所选设备的 FP32、批量 1、44.1 kHz 两秒分块、50% 重叠。只取 `restored`，不会生成互补轨。模型在数字静音上可能产生很弱的残留。通过有限性检查后将整条静音声道保持为零，记录 `inference.raw_silence_peak` 和 `silent_channels`。44.1 kHz 工作源直接推理和后处理，需要新版 `dsee-compat` 的独立后处理支持。异率支路回到 48 kHz 时只容许末端一帧的舍入差，补齐或裁去后严格等长。

`--postprocess` 仅支持 `auto`，省略时也执行。原轨和预测轨使用相同的临时衰减写为 PCM32，运行 `postprocess --mode combined --mix auto`，参考延迟固定为 0。12 kHz 以下保留参考，12–15 kHz 余弦过渡，更高频段按每轨自动权重混入预测信号。输出还原临时增益，保留浮点余量，检查帧数、静音和 200 Hz–8 kHz 零延迟相关性。保护频段能量足够时要求相关性高于 0.9999，功率相对变化小于 1%。该频段无有效信号或片段短于 5 ms时，相关性记为空。自动权重回退或为零时查看 `warnings`、`postprocess.auto_mix.reason` 和 `postprocess.effective_mix`。报告另含模型、工具及音频摘要。修复质量仍需试听，可用 `compare` 比较。独立 WAV 按具名外部轨冻结，原曲与原轨都保留，配方重放无需推理或后处理工具。

### 3. 冻结与分解

```sh
mremix stems freeze prepared voice layers band --structure structure.json \
  --select lead_back_vocals,six_stem_guitar,six_stem_bass,drums_kick -o frozen
mremix stems list frozen --json
mremix decompose frozen/stems_manifest.json --method multichannel_wiener -o split
mremix residual frozen/stems_manifest.json -o front.wav
mremix analyze front.wav
```

- 冻结时依次提供工作源、父分支和子分支。分支结果按哈希认领父轨。也可传入 `kick=kick.wav` 等明确指定的已对齐外部分轨。文件应具有相同采样率、顺序、时间原点和帧数。外部分轨的录制延迟需要在导入前对齐。
- `--select` 指定正式可用的 ID。没有选择且没有校准时，模型结果保留为候选。传入外部具名轨即为显式选择。使用 `stems calibrate known_target.wav known_background.wav -o calibration.json` 从已知混合构造四档泄漏，再以 `stems freeze --calibration calibration.json` 应用。评分基于候选和残差的绝对相关，仅为启发式量测。自动准入要求校准分数至少 0.35，整轨至少 −52 LUFS 且为直接预测。父子轨、相同音频及同组估计不得重复作为完整先验。
- `stems combine A.wav B.wav --method blend --weight 0.6 -o fused.wav` 以 B 的权重融合。另可选择 `add`、`subtract`。合并结果可按具名外部轨导入。
- `decompose` 和 `residual` 可传 `--stem id1,id2`，默认 `multichannel_wiener`，另有 `joint_power_mask` 和 `complex_consistency`。这三种算法的周期平方根 Hann 窗为 4096，步长 2048。需要兼顾瞬态时可选下述双分辨率方法。对象塑形前检查逐采样重构，误差必须小于 10⁻⁶。独立分解用于分析，场景通过清单和算法绑定源，不依赖这些临时 WAV。

#### HPSS 双分辨率联合分解

鼓点、拨弦和持续音重叠时，可用 `multichannel_wiener_transient` 比较起音前的泄漏。独立分解、前方残差和场景初始化要选同一算法与声部。

```sh
mremix decompose frozen/stems_manifest.json --method multichannel_wiener_transient -o split-hpss
mremix residual frozen/stems_manifest.json --method multichannel_wiener_transient -o front-hpss.wav
mremix scene init frozen/stems_manifest.json --method multichannel_wiener_transient -o hpss.json
```

先从工作源减去全部先验轨。对每条先验轨和剩余信号分别执行 HPSS。时间方向取相邻 9 帧的能量中位数估计持续音，频率方向取相邻 9 个频点的中位数估计打击声。只有高于时间中位数的能量参与瞬态提取，左右声道共用同一软遮罩。

瞬态走 1024 点窗、512 帧步长，互补的谐波和稳态部分走 4096 点窗、2048 帧步长。两路分别对全部入选轨做联合多声道 Wiener 分解，按原时钟叠加，保留 19–20 kHz 余弦滚降。最后从原工作源减去实际输出轨得到前方残差。可在 `decomposition.json` 中核对 `hpss` 和 `max_reconstruction_error`。两次求解会增加运算和内存开销。场景会记录方法，切换方法时分解缓存独立，重放只需冻结素材。

### 4. 编排与检查

```sh
mremix scene init frozen/stems_manifest.json -o scene.json
mremix object split scene.json --object lead_back_vocals --topology center_mid -o vocal.json
mremix object move vocal.json --object six_stem_guitar --section chorus_1 \
  --left-xyz=-0.95,0.45,0.55 --right-xyz=0.95,0.45,0.55 \
  --size 0.3 --ramp-frames-512 32 -o space.json
mremix automation space.json --object lead_back_vocals --bar 2 \
  --gain-db=-1.5 --ramp-samples 4800 -o level.json
mremix inspect level.json
mremix scene validate level.json
mremix preview level.json --section chorus_1 --renderer room-binaural \
  --hrtf-from macindecode -o chorus.wav
```

请用实际的段落名替换 `chorus_1`。局部预览先计算完整场景的 DSP 状态，渲染时按时间窗截取。指定 `--work-dir` 可跨命令复用分解和处理器输出。`--solo NAME` 与 `--mute NAME` 可在预览时临时覆盖监听。编译前须清除工作状态里的独听和临时静音。

| 操作 | 方式 |
|---|---|
| 建立场景 | `scene init` 默认加入已获准的声部。可用 `--empty`、`--stem`、`--name`、`--method` 自行指定 |
| 添加或移除 | `object add`、`object remove` 通过 `--object ID` 指定 |
| 位置与宽度 | `object set`、`object move` 设置 `--xyz` 或一对左右坐标和 `--size`。单点应用于该逻辑对象的全部单轨 |
| 拓扑 | `object split --topology` 接受 `stereo_pair`、`center_mid`、`mono_energy_match`、`mid_side_split`、`directional_mono`、`directional_split` |
| 分组及路由 | `route --object ID --group GROUP`，也可设置 `--send-db` 或前方残差坐标 |
| 临时监听 | `object mute`、`object solo`，用 `--off` 恢复。需要成品静音时用 `automation --off` |
| 时间 | `--sample` 与 `--at` 分别表示从 0 开始的采样与秒。`--beat` 和 `--bar` 从 1 开始。`--section` 引用冻结曲式 |
| 时钟 | 音频自动化使用采样时钟。空间起点取最近的 512 帧网格，正中取前者。整段不得穿过中心禁区。刻意左右反转加 `--allow-lr-flip` |

#### 从立体声恢复单对象声像

适用于同一个声音按不同音量分配到左右的声部。场景默认仍使用 `stereo_pair`。先检查冻结分轨，再选择要转换的对象。示例中的 `guitar` 换成实际 ID。

```sh
mremix stems analyze frozen --stem guitar --json
mremix object split scene.json --object guitar --topology directional_mono -o tracked.json
mremix analyze tracked.json --json
mremix preview tracked.json --solo guitar --renderer room-binaural -o direct.wav
mremix preview tracked.json --solo front --renderer room-binaural -o front.wav
mremix preview tracked.json --renderer room-binaural -o mix.wav
```

- `stems analyze` 的 `metrics.directional_mono` 和 44.1 或 48 kHz 立体声 WAV 的 `analyze` 给出适用性、可靠窗口能量占比、初始 X 和斜坡数。只分析片段时结果只代表该片段。`object add`、`object set`、`object split` 选用新拓扑时读取整条冻结轨。可以用 `--dry-run` 先看轨迹。
- 每 1024 帧分析一次 4096 帧邻域的左右协方差，按第一主成分估计同相声像。主成分至少占 85% 能量，左右相关系数至少 0.5，近乎单边的信号放宽相关要求。可靠窗口占有效能量不足 60% 时拒绝转换，保留原工程。双录、明显反相、延迟扩宽及混响主导的声部建议保留对象对。
- 采用前方等功率参考模型，`θ = (X + 1) × π/4`，左右增益为 `cos θ` 和 `sin θ`。例如 `L = 0.8 S`、`R = 0.6 S` 对应 `X ≈ −0.181`。Y 固定为 1，Z 固定为 0。仅当能量加权的 X 标准差不超过 0.08 且有效窗口（能量高于峰值 −30 dB）不存在显著局部偏离（连续两窗同侧偏离 ≥ 0.15 或 ≥ −20 dB 强瞬态偏离 ≥ 0.25）时才固定在均值；否则在 0.25 平滑半径内平滑并简化成对齐 512 帧的斜坡，避免高潮居中段淹没安静段左右声像或把快速左右交替平均到中间。为减小不同渲染器插值行为的影响，大幅移动按时间网格尽量细分到每步 X 变化不超过 0.04。自然移动可以经过中线。
- 混音在声部和组 DSP、低频路由之后，按记录的原声像投影出一条单声道轨。局部方向不可靠时减少提取，差额逐声道送回现有的前方残差。独听该对象只听到主体。`analyze tracked.json` 的 `processing.directional_mono.guitar` 记录主体和残差各自相对输入的能量，以及参考模型下的最大重构误差。此误差在前方与母线处理、对象重定位及量化之前测量。7.1.4 的中置分配和双耳滤波会改变最终输出。
- `source_pan` 随场景和配方保存。默认 `follow: true`，写入 ADM 时使用检测到的轨迹。用 `object set --xyz` 或 `object move` 改为手动编排后，输出使用手动位置和移动（同时在命令输出的 `warnings` 返回 `source_pan_follow_disabled` 提示），提取仍使用原始轨迹。仅调增益不影响跟踪。无手动移动时可再执行一次 `object split --topology directional_mono` 恢复跟踪。

#### 按时频声像拆成多个对象

同一条立体声分轨里有几个不同方向的声源时，可以试用 `directional_split`。它还可以只提取一部分位置稳定的声音，把其他成分留在前方。单一声源且左右波形高度相似时，优先试用 `directional_mono`，避免额外的频谱处理。

```sh
mremix stems analyze frozen --stem guitar --json
mremix object split scene.json --object guitar --topology directional_split --dry-run
mremix object split scene.json --object guitar --topology directional_split -o split.json
mremix analyze split.json --json
mremix preview split.json --solo guitar:1 --renderer room-binaural -o first.wav
mremix preview split.json --solo front --renderer room-binaural -o front-split.wav
mremix object set split.json --object guitar:1 --xyz=0,1,0.25 --gain-db -1 -o placed.json
```

`object add` 和 `object set` 也可以选择该拓扑。先查看 `directional_split.components`，子对象从 1 编号，数量为 1 至 3。检测不到可靠峰时，命令提示保留 `stereo_pair`，不会写入新场景。整条分轨只参与一次联合分解，每个子对象各占一条 ADM 对象轨，残差复用前方两轨。

- 用 `guitar:1`、`guitar:2` 等名称进行 `object set`、`object move`、独听和静音。各自可调位置、尺寸和静态增益。手动移动只替换该对象的输出轨迹，写入场景的 `source_pan` 仍用于提取。需要左右反转时给相应子对象加 `--allow-lr-flip`。
- 用 `guitar` 操作整个声部。声部 DSP、分组、增益自动化与 LFE 发送在拆分前生效。子对象增益和静音在计算立体声残差之后生效。独听 `front` 会听到所有声部共同的前方残差。
- `stems analyze` 的 `metrics.directional_split` 和 44.1 或 48 kHz 立体声文件的 `analyze` 提供分桶结果。`bucket_energy_fractions` 的 41 个值对应 X 从 −1 到 1，间隔 0.05。相邻桶按距离分配能量，合计为候选时频点的能量占比 `reliable_energy_fraction`。`concurrent_energy_fractions` 依次给出支持至少一、二、三个方向的帧占全轨的能量比例。`peak_energy_fractions` 只统计这些帧中按强弱排名的第一、第二、第三个峰各自占全轨的能量。峰的强弱排名会随时间改变，子对象编号保持不变。
- 用 `analyze split.json` 查看 `processing.directional_split.guitar`。其中每个 `mono_energy_fraction` 是实际提取的单轨能量相对送入拆分器的能量，未计子对象增益。软掩码会让对象与残差保留部分相关性，这些比例相加不一定为 1。参考重构误差按原始轨迹和前方残差逐采样验证，无法衡量串音与主观音质。

分析采用 4096 点 STFT、2048 帧步长和 5 帧 × 3 频点邻域。默认要求可靠时频点至少占全轨能量的 12%，有候选峰的帧至少占 20%。每帧聚类后，只有连续三帧中同时存在的多个方向才能增加对象数。对应帧的能量需达到全轨的 10%，新增峰自身的能量需达到全轨的 5%。

交替出现的峰通常共用一条移动轨迹。单峰超过当前分析帧能量的 35% 时，即使只持续一帧也能参与跟踪。较弱的峰还需要相邻帧支持。平滑时跳过与当前峰相距 0.25 或更远的声像，避免把快速交替的左右声源平均到中间。方向分散且缺少强峰时，仅尝试提取全轨中较稳定的方向。

多个窄峰反复同时出现时优先使用固定位置。如果其他位置也有同样数量的峰持续并发，且这些帧合计占全轨能量的 10% 以上，拆分器会跟踪位置变化。可独听各子对象并检查 `mono_energy_fraction`，确认换位前后的声音都已提取。

混音按冻结的轨迹共同分配软掩码，逆变换后按等功率参考模型扣除主体。声像接近、频谱重叠或轨迹交叉时，无法保证对象始终对应同一件乐器。

#### 空间线索与对象提取

[合成信号验证](validation/spatial.md)展示了如何检查起音时差、选区分频、对象提取与离线重放。

`analyze` 和 `stems analyze` 可选分析 44.1 或 48 kHz 立体声。用 `--spatial-cues` 查看摘要，加 `--spatial-events` 查看每次起音。只用后者也会输出摘要。原曲的报告在 `spatial_cues`，冻结分轨的报告在各自的 `metrics.spatial_cues`。场景对象可能是互相独立的单声道，分析空间线索时请直接指定立体声文件或分轨清单。

下例假设输入片段的 0.2–0.85 秒内有一组敲击。请按自己的起音报告调整选区和移动时间。只读空间分析可以直接使用 44.1 或 48 kHz 立体声 M4A，工具通过本机 FFmpeg 解码第一条音轨，并在读取后清理临时 WAV。冻结工作源仍使用 WAV。已有 44.1 或 48 kHz 双声道 WAV 可跳过转换。已有场景可直接从 `object extract` 开始。

```sh
mremix analyze input.m4a --start 0.2 --end 0.85 --spatial-events --json
ffmpeg -i input.m4a -map 0:a:0 -c:a pcm_s24le source.wav
mremix analyze source.wav --start 0.2 --end 0.85 --spatial-events --json
mremix stems freeze source.wav -o original
mremix scene init original/stems_manifest.json --empty -o base.json
mremix object extract base.json --object hits --start 0.2 --end 0.85 --dry-run
mremix object extract base.json --object hits --start 0.2 --end 0.85 -o hits.json
mremix object set hits.json --object hits:1 --bass-route full -o full.json
mremix preview full.json --solo hits:1 --renderer saf-binaural --start 0.2 --end 0.85 -o hit.wav
mremix preview full.json --mute hits:1 --renderer saf-binaural --start 0.2 --end 0.85 -o rest.wav
mremix analyze full.json --json
```

**读懂测量结果。** `sample` 和 `seconds` 从原文件开头计时。起音先在 1 ms 网格上检测，再在选中的块内用原始 PCM 逐采样定位，按左闭右开的选区归属，用 1024 帧窗分析，持续音用 4096 帧窗。选区外的上下文可用于测量，事件列表只包含选区内起音。摘要中的 `strongest_window` 是能量最大的长窗，不能代替某次起音的数据。

- `right_lead_samples` 和 `right_lead_ms` 为正表示右声道领先。`right_minus_left_db` 为正表示右声道电平更高。时差在 ±48 个采样内搜索，结合归一化互相关、部分白化与 GCC-PHAT，并用互谱相位校验。时间差不可用时返回 `null` 及 `reason`。单边静音时仍可从等功率电平声像 `level_pan` 判断响的一侧，范围 −1 至 +1。
- `bands` 按频带给出电平差、左右互谱相位和按估计时差对齐的相干程度。`delay_confidence` 描述时差峰的支持度。它与提取轨迹的置信度分开计算，二者都不是角度正确率。
- 纯音量声像沿用前方等功率模型，只有右声道发声对应 `[1,1,0]`。可靠时差与相位支持向两侧延伸时，输出可到达 `[±1,0,0]`。这是前半平面内的混音建议。普通立体声里的延迟也可能来自扩宽或混响，不能据此推断前后和高度。

**选择来源和候选。** `--object` 为新提取组命名。省略 `--stem` 使用冻结原曲，不要求 MLX。加 `--stem ID` 使用已加入场景的分轨实际分配结果。范围可选整曲、秒数区间或 `--section`。同一来源的提取区间不能重叠，原曲和分轨允许在同一区间共存。

```sh
mremix stems analyze frozen --stem other --spatial-events --start 0.2 --end 0.85
mremix object extract scene.json --stem other --object fx --start 0.2 --end 0.85 --dry-run
mremix object extract scene.json --stem other --object fx --start 0.2 --end 0.85 --select 1 -o isolated.json
mremix object set isolated.json --object fx:1 --strength 0.8 --confidence 0.5 -o conservative.json
mremix object set conservative.json --object fx:1 --xyz=1,-0.4,0 --gain-db=-2 -o rear.json
mremix object move rear.json --object fx:1 --at 0.5 --xyz=1,0,0 --ramp-frames-512 8 -o moved.json
mremix object set moved.json --object fx:1 --follow -o automatic.json
```

每组按证据建立 1～3 个对象，按首次可靠位置从左向右编号。三个同向起音可共用一轨。没有可靠候选时不写新场景。`--select` 接受以逗号分隔的候选编号，选中后按原先顺序从 1 重新编号。选区很长时，先后出现的声音可能共用轨迹。音色或方向接近、声源交叉时要独听确认。所有对象仍受场景 118 轨上限约束。

**调整提取和位置。** `--strength` 默认为 1，`--confidence` 默认为 0.35，二者范围均为 0–1。按时频点联合分配，再应用各对象的比例与门限。降低强度或提高门限会把更多声音留在来源。强度为 0 退还该目标的份额。静音只关输出。用 `object remove --object hits` 移除整组。

`object set --xyz` 或 `object move` 会接管该子对象的整条输出轨迹。`--follow` 清除手动位置和移动并恢复自动轨迹。移动、尺寸和音量不参与提取。自动运动沿前方和两侧移动，按 512 帧对齐。手动移动仍受监听区和左右反转保护。

**低频路由。** 在 `object extract` 时为整组设置，或用 `object set --object hits:1` 只改一个对象。

| `--bass-route` | 处理 |
|---|---|
| `inherit` | 默认。低段留在来源，继续走原路。普通轨保留约 90 Hz 以下，已有分频或发送时考虑对应频率。原曲混合提取取 90 Hz 和相关分频点、发送低通中的较大值。 |
| `full` | 已可靠提取的低频随对象移动，不另发 LFE。 |
| `crossover` | 线性相位互补分频，低段送 LFE。`--frequency` 范围 20–120 Hz，默认 80 Hz，`--send-db` 默认 0 dB。关闭 LFE 或安排数字静音时，低段交还对象。 |
| `send` | 保留全频主路，另向 LFE 总线发送一次，`--send-db` 默认 −6 dB。关闭总线只停止发送。 |

独听提取对象时包含专属 LFE。预览可再加 `--mute lfe` 单听主路。分频高于 LFE 总线低通时检查 `lfe_crossover_above_lowpass`。继承模式的低频仍在原路，独听对象时可能听不到敲击的低频冲击。

**核对扣除与重放。** 先从工作源扣除原曲对象，参与联合分解的已有分轨也应用相同的复数投影，再从分配后的分轨提取。无需重跑分轨模型。重叠窗可能改变选区边缘附近的分轨比例。未提取部分沿用已有路由。

`analyze 场景.json` 的 `processing.spatial` 列出各组的提取能量、残差能量和最大参考重构误差，`processing.spatial_bass_routes` 列出逐对象路由。误差在输出位置、增益和总线处理前按原投影检查。对象与残差可能相关，能量比例不要求相加为 1。独听对象、静音对象和原曲对照能发现单靠求和无法揭示的串音。

提取参数、来源和轨迹保存在场景和配方中。只在指定 `--work-dir` 时跨命令复用分解缓存。重放到 `--until decompose` 时，额外的 `spatial+objects.wav` 按场景提取组和子对象顺序包含提取后的单声道，尚未执行输出端增益与独立低频发送。

### 5. DSP 和独立 LFE

```sh
mremix dsp eq level.json --object lead_back_vocals --filter high_shelf \
  --frequency 10000 --gain-db 1.2 --q 0.707 -o tone.json
mremix dsp compressor tone.json --object six_stem_bass --sidechain drums_kick \
  --threshold=-18 --ratio 3 --attack-ms 4 --release-ms 80 -o band.json
mremix dsp chain band.json --object six_stem_bass
mremix lfe sources band.json
mremix lfe send band.json --stem drums_kick --send-db=-1 -o kick.json
mremix lfe send kick.json --stem six_stem_bass --send-db=-5.5 -o low.json
mremix lfe synth low.json --stem drums_kick --kind glide --at 2.0 \
  --frequency 58 --end-hz 34 --duration 0.28 -o hits.json
mremix lfe automate hits.json --section verse_1 --gain-db=-6 -o verse.json
mremix lfe automate verse.json --section chorus_1 --gain-db 0 -o mix.json
mremix lfe analyze mix.json
mremix lfe align mix.json --start 1 --end 3
mremix lfe solo mix.json -o lfe.wav
```

- `dsp` 处理链可作用于 `--object` 或 `--bus`，母线为分组名、`front`、`master` 或 `lfe`。用 `dsp chain --action move --index 1 --to 0` 重排，索引从 0 开始。另支持 `list`、`bypass`、`enable` 和 `remove`。编辑时须指明新输出路径。
- 旧版 `eq` 与 `dynamic-eq` 的滤波类型为 peak、highpass、lowpass、high_shelf、low_shelf、bandpass。`compressor` 和 `expander` 默认使用峰值检测、阈值、比率、攻击、释放和补偿增益。`transient` 以 `--amount` 和 `--gain-db` 控制起音与延音。`deesser` 以 `--frequency` 和 `--q` 检测，`--amount` 限制衰减。动态处理默认联动，可显式 `--unlinked`。`saturation` 使用 4 倍过采样，`--amount` 为驱动 dB。`gain` 使用 `--gain-db`。处理前后电平见 `analyze mix.json --json` 的 processing.dsp。
- 要突出底鼓，可从贝斯发送比底鼓低 3–6 dB 开始，分段对照重拍和长音。默认处理后发送会带入贝斯侧链，合路可能削峰填谷。用 `lfe send --pre` 对照对象处理前信号，或单独用 `lfe duck --stem drums_kick --amount 2` 控制其他对象的处理后发送，避免重复闪避。
- 只在具有主路的对象上使用 `crossover`。新场景为已选 kick、bass、sub_synth 建立发送。没有有效来源时保持静音。母线默认 22 Hz 高通、80 Hz LR4 低通和 −6 dB trim。可设置 `--highpass`、`--lowpass`（60–100 Hz）、`--trim`、`--delay` 和 `--polarity invert`。
- `lfe synth` 可选 `hit`、`glide`、`subharmonic`、`subharmonic_pll`。前两项按单次事件或 `--downbeats` 触发。`lfe automate` 可按时间设置母线或单个发送的 `--gain-db`，`--off` 关闭发送。使用 `--silent --start S --end E` 安排数字静音。`lfe send --off` 关闭整个 LFE 设计并恢复主路。成品静音对照由 qc 单独制作，保持主路 PCM 和母带设置。
- `lfe align` 给出前方对象求和代理的延时与极性建议，正延时表示推迟 LFE。实际叠加须在各自渲染端检查。对母版运行 `lfe solo master.adm.wav -o printed.wav` 可直接取第 4 轨电平。
- `compare A.wav B.wav` 要求采样率、帧数、声道及顺序相同。`meter` 和 `analyze` 可传 `--start S --end E`。场景和带曲式的冻结清单另支持 `--section`。原始对象轨不当作扬声器布局求综合响度。

#### 离线延迟补偿与声道选择

处理节点在自身输出端补偿算法延迟，保留原帧数和用户指定的 LFE 延时。`latency_samples` 表示内部延迟，有补偿时 `effective_offset_samples` 应为 0。基础算法沿用 `dsp-v1` 缓存，扩展算法使用 `dsp-v2`。修订后的自动释放和 `tube` 饱和使用 `dsp-v3`，处理日志中记录 `dsp_version` 为 3。同时启用 `--match-level` 与 `mix` 自动化的饱和节点使用 `dsp-v4`，先按曲线混合，再补偿整轨 RMS。正交谐波生成的 `harmonic_bass` 和默认联动检测的 `resonance` 使用 `dsp-v5`。旧构建的独立 QC 和旧配方重放会按原日志选用原算法。

`dsp eq`、`master eq` 和 `dsp dynamic-eq` 支持 `--channel-mode stereo|mid|side|left|right`。默认沿用原有全通道处理。显式选择时，组内按成员成对处理，主母线只选明确配对的前方残差、`stereo_pair`、`direct_ambience` 环境声及单声道拓宽产生的左右声道。独立对象、拆分子对象与正负 Side 分量不自行配对。查看 DSP 日志的 `channels.processed` 和 `channels.skipped`。单声道 LFE 拒绝左右或 M/S 选择。

#### EQ 与动态处理

静态 EQ 新增 `--filter notch|allpass|tilt`，倾斜量为高低端增益差。高低通支持 `--slope 12|24|48`（dB/oct）及 `--family butterworth|lr`（默认 Butterworth），指定后按阶数决定 Q。两项都省略时仍使用原二阶 Q。

静态 EQ 可加 `--phase linear --taps 8193`，用对称 Kaiser 窗 FIR 近似所选滤波器的幅频响应。长度为 65–16385 的奇数，默认 8193。阶数不足时极窄频带的响应会变宽。自动补偿 `(taps − 1) / 2` 帧延迟。全通相位旋转不支持该模式。省略相位选项或用 `--phase minimum` 时走 IIR。

压缩和扩展支持 `--detector peak|rms`、`--knee-db 0..24`、`--sc-highpass 20..500` 和 `--sc-lowpass Hz`。RMS 对功率做攻释平滑后开方。侧链滤波只进入检测器，低通必须高于高通且低于 24 kHz。

`dsp compressor` 和 `dsp expander` 可指定 `--lookahead-ms 0..10`、`--mix 0..1` 和 `--auto-release`。检测器可提前最多 480 帧，干湿路径同步补偿。自动释放同时跟踪快速变化和持续电平。快速通道使用设定的攻击时间和四分之一的释放时间，持续通道使用两倍攻击时间（至少 30 ms）和完整释放时间。

`dsp dynamic-eq --engine svf --direction down --threshold -18 --ratio 3 --max-range-db 6` 使用状态变量滤波器平滑调节 `peak`、`high_shelf` 或 `low_shelf`。down 衰减高于阈值的部分，up 提升低于阈值的部分。省略方向时正增益选 up，否则选 down。范围默认取增益绝对值，零增益时为 6 dB。比例 1 时不作动态调节。不选新引擎仍用旧算法。

`dsp deesser --mode wideband_shelf` 由带通检测驱动高频搁架衰减，`--amount` 限制范围。默认 `split_band` 保持旧减法算法。`mremix preview mix.json --object vocal --delta-audition 0 -o removed.wav` 可听第 0 个去齿音节点输入减输出，跳过同一链的后续节点。也可用 `--bus` 指定总线。该选择不写入场景或配方。

`dsp saturation --topology tanh|tube|tape|soft_clip --amount 6 --mix 0.5` 启用新版 4 倍饱和。tube 引入非对称谐波并隔直，tape 柔化高频。用 `--band-low-hz` 和 `--band-high-hz` 限制处理与差值混回范围。`--match-level` 按联动组的处理前后 RMS 做电平补偿，增益在 0.25–4 倍内，极低电平跳过。省略新增选项时保留旧版 tanh。

#### 处理后侧链

`mremix dsp compressor mix.json --object bass --sidechain kick --sidechain-tap post_dsp --threshold -18 --ratio 3 -o ducked.json` 让底鼓处理链与增益自动化后的信号触发贝斯压缩。指定组名时取该组处理后的成员通道。两种来源都在低频路由和对象拆分前取值。默认 `raw` 仍读冻结分轨。

启用 `post_dsp` 时，临时独听或静音保留控制信号和组内联动。已旁路的节点和已关闭的 LFE 母线不会触发这种保留。用 `automation --off` 让触发源在成品中归零。侧链可跨组，但不能引用拆分子对象、自己或依赖自身的组。场景校验会列出循环路径。

#### 进阶混音与频谱处理

以下命令以含 `kick`、`vocal` 的 `scene.json` 为例。每步写新场景，参数单位为 Hz、毫秒或 dB。大多数节点都能用 `--object` 选声部，或用 `--bus` 选母线。

```sh
mremix route scene.json --object kick --group rhythm -o grouped.json
mremix dsp gate grouped.json --object kick --open-threshold-db -35 \
  --close-threshold-db -45 --hold-ms 30 --range-db 48 --lookahead-ms 2 -o gated.json
mremix dsp multiband gated.json --bus rhythm --phase linear -o bands.json
mremix dsp resonance bands.json --object vocal --channel-mode mid \
  --threshold 9 --sharpness 1 --min-hz 2000 --max-hz 4000 --max-cut-db 4 -o smooth.json
mremix dsp debleed smooth.json --object vocal --sidechain rhythm \
  --sidechain-tap post_dsp --strength 0.6 --floor-db -24 --return-to-front -o clean.json
mremix dsp align clean.json --object kick --delay-samples -1.25 --polarity normal -o aligned.json
mremix dsp bass-mono aligned.json --bus master --frequency 110 --mix 0.8 -o narrow.json
mremix dsp harmonic_bass narrow.json --object kick --frequency 120 \
  --second 0.15 --third 0.08 -o bass.json
```

- `gate` 的关闭阈值须低于开启阈值。最后一次超过关闭阈值后保持 `--hold-ms`，再按释放时间关门。`--range-db` 是最大衰减量，侧链可用 `--sc-highpass` 和 `--sc-lowpass`。
- `multiband` 默认四段，分频点为 120、1500、8000 Hz。默认使用 LR4，`--phase linear` 使用互补 FIR。每段的前瞻和分频延迟分别补偿。LR4 旁路动态处理时仍保留分频器的相位响应。
- `resonance` 根据邻近频带的对数功率判断窄峰。阈值是峰相对背景的突出量，`--sharpness` 控制超过阈值后的衰减强度。默认对多声道取平均功率联动衰减以保持声像，可加 `--unlinked` 独立检测。可以用 `mremix preview smooth.json --object vocal --delta-audition 0 --renderer triple-balance -o resonance.wav` 试听该节点削去的部分。
- `debleed` 只接在声部上。强度为 0–1，衰减下限为 −120 至 0 dB。`--return-to-front` 将节点输入减输出的差额回送前方残差。逐样本互补只在该节点处成立。
- `align` 支持 ±50 ms 的提前或延后。选择 `--delay-ms` 或 `--delay-samples`，精度为 0.01 个采样。可叠加 `--polarity invert` 和 `--allpass-hz 65 --q 0.707`。用户指定的时间偏移保留。
- `bass-mono` 仅收窄 Side，保持 Mid。可加 `--phase linear`。主路 `harmonic_bass` 通过零延迟正交解析信号从低频生成二、三次谐波，两个系数独立取 0–1，避免静音段残留偏置。LFE 另有半频合成。

可用 `mremix dsp multiband scene.json --object kick --bands config.json -o configured.json` 设置 2–4 段。分频点须严格递增，段数比分频点数多一。下例低段压缩、高段扩展。省略参数的频段默认采用压缩，阈值 −20 dB、比率 3、攻击 5 ms、释放 100 ms、全湿、无前瞻、补偿 0 dB。

```json
{
  "cuts_hz": [150],
  "bands": [
    {"kind": "compressor", "threshold": -24, "ratio": 2, "lookahead_ms": 3, "mix": 0.7},
    {"kind": "expander", "threshold": -45, "ratio": 1.4, "release_ms": 120}
  ]
}
```

#### 段落级参数自动化

```sh
mremix dsp eq scene.json --object vocal --filter high_shelf --frequency 6000 -o shelf.json
mremix automation shelf.json --object vocal --index 0 --parameter gain_db \
  --value 2 --section chorus_1 --section-only --ramp-samples 4800 -o brighter.json
mremix dsp chain brighter.json --object vocal --action list
```

用 `--object` 或 `--bus` 和从零开始的节点索引选择目标。曲线保存在节点里，移动和删除时跟随节点。时间参数与声部电平自动化共用采样时钟。`--section` 默认从段落起点开始并保持到下一控制点。加 `--section-only` 时，在段内完成两次余弦过渡，段末恢复至段前的有效值。上例用 100 ms 过渡。拒绝重叠控制点和放不下过渡的段落。

| 参数 | 适用范围 |
| --- | --- |
| `gain_db` | 增益节点、最小相位峰值、搁架或倾斜 EQ |
| `frequency` | 最小相位 EQ 和 SVF 动态 EQ |
| `max_range_db` | SVF 动态 EQ |
| `threshold` | 压缩、扩展 |
| `mix` | 压缩、扩展、饱和、低频收窄，取值 0–1 |
| `bypass` | DSP 链节点，1 旁路、0 启用。保持内部状态并在对齐后切换 |

线性相位 EQ 保持固定曲线，只支持平滑旁路。整节点 `dsp chain --action bypass` 优先。改变采样延迟、处理拓扑和侧链来源需要编辑场景。

#### 低频分频和相位

```sh
mremix lfe crossover scene.json --stem kick --frequency 100 --lowpass 80 \
  --mode lr4_complementary -o crossed.json
mremix lfe align crossed.json --band 30,100 --search 480 --json
mremix lfe phase crossed.json --allpass-hz 65 --allpass-q 0.707 -o phase.json
mremix lfe synth phase.json --stem kick --kind subharmonic_pll --gain-db -16 -o sub.json
mremix lfe limit sub.json --ceiling -6 -o protected.json
```

默认 `subtractive` 保持旧配方。新模式 `lr4_complementary` 配对低通与高通，`linear_phase` 用对称 FIR 分出互补两路。当分频点不高于母线低通时（`lfe_crossover_version = 2`），互补分频的低段不再重复经过母线 LR4 低通（母线低通仅作用于普通并行发送、减法发送与合成层；若 LFE 总线链启用饱和或谐波节点，则仍做末级带限），从而保持主路与 LFE 平坦互补并消除 `lr4_complementary` 与普通发送之间的 8 阶滚降与群延时错位。未记录 `lfe_crossover_version` 的历史 v2 配方自动沿用旧路径逐字节重放。调推子仍按原比例分频，关闭发送或安排数字静音时把低频交还主路。最终 LFE 还受单声道合并、高通、增益和延时影响。

发送分频点可以高于母线低通。上例保留 100 Hz 和 80 Hz，此时仍会经过母线低通（且对 `lr4_complementary` 主路补加母线低通全通相位），`lfe_crossover_above_lowpass` 提示母线低通在 100 Hz 额外衰减约 10.7 dB。此数值不代表最终合成声场的衰减。

重放未带 `lfe_crossover_version` 的历史配方时，若启用的 `lr4_complementary` 分频点超过母线低通的 75% 且不高于母线低通，`lfe_crossover_near_lowpass` 会给出额外衰减 `attenuation_db` 和两级低通的合计衰减 `combined_attenuation_db`。新场景在分频点不高于母线低通时已改为单级低通，不再产生二次滚降。

对场景运行 `lfe analyze`、`lfe align`，或用构建报告做独立 `qc`，在顶层 `warnings` 查看 `lfe_mixed_send_phase`。它逐对比较互补分频发送和普通发送在母线低通后的实际合路贡献（例如 `linear_phase` 零相位分频与 IIR 母线低通的普通发送混用，或分频点显著偏离母线低通时），当 25–80 Hz 出现净相消（`sum_delta_db < -0.5` 或完全抵消）时发出提示；历史配方重放保持原有诊断口径。可用 `--section` 或 `--start`、`--end` 缩小场景分析区间。只有合路音频的 ADM 或单声道文件无法还原各路发送。

测量在工程采样率下使用 16,384 点 Hann 窗和半窗步长。短于一窗时补零，短于 100 ms 时跳过。仅统计两路在 25–80 Hz 都高于 −100 dBFS 的窗口。`correlation` 是能量加权的零延迟相关系数，`sum_delta_db` 为 10 log₁₀(合路功率 / 两路各自功率之和)。负值表示该频带发生净相消，完全抵消时 `complete_cancellation=true` 且 dB 值为空。告警提示路由混用，相关接近零时仍须看功率变化。若怀疑局部重拍抵消，可分段复测。新告警不写入 v2 配方绑定的处理日志。

对场景执行 `lfe analyze` 或 `lfe align` 时，`phase.bins` 按工程采样率选择中心频率在 30–100 Hz 内的有效频点。`--band` 可单独指定对齐估计使用的频段。

`lfe align` 按对象当时的位置计算前方参考，在全曲或指定区间选取共同低频能量最高的 30% 窗口。检查 `alignment.reliable`、`agreement`、`sections` 和群延时。若能量不足或段落冲突，延时、极性建议为空。分析保持只读。用 `lfe phase --off` 清除全通设置。

`subharmonic_pll` 以锁相振荡器跟踪半频，失锁后平滑关闭。`lfe limit` 在母线高通和电平处理后独立限制 LFE，默认上限 −3 dBTP，可用 `--off` 关闭。查看 `processing.lfe_limiter` 中的实测峰值与衰减。全局母带仍独立复测项目上限。

#### 空间效果与尾音

```sh
mremix object split scene.json --object vocal --topology direct_ambience -o split-voice.json
mremix object set split-voice.json --object vocal:ambience \
  --left-xyz=-1,-1,0 --right-xyz=1,-1,0 --gain-db -3 -o rear.json
mremix dsp decorrelate rear.json --object vocal --strength 0.4 -o wide.json
mremix scene tail wide.json --tail-padding-samples 96000 --fade-in-ms 2 --fade-out-ms 15 -o tail.json
mremix aux delay tail.json --aux echo --object vocal:direct --division 1/8 \
  --xyz=0,-1,0 --send-db -12 -o echo.json
mremix aux reverb echo.json --aux hall --object vocal:ambience \
  --decay-ms 1600 --pre-delay-ms 12 --damping 0.35 --diffusion 0.85 -o hall.json
mremix aux send hall.json --aux hall --object kick --pre --send-db -18 -o sends.json
mremix aux automate sends.json --aux echo --object vocal:direct \
  --section chorus_1 --off --ramp-samples 4800 -o stop.json
mremix aux automate stop.json --aux hall --return 1 --gain-db -3 --beat 2 -o level-fx.json
mremix aux move level-fx.json --aux echo --return 1 --sample 8192 \
  --xyz=0,-1,0.2 --ramp-frames-512 8 -o space-fx.json
```

`direct_ambience` 从相干的左右声道中提取单声道直达声，剩余信号形成一对环境声对象。`vocal:direct` 和 `vocal:ambience` 各自支持定位、增益、独听、静音和发送。两条分支可在同一时刻移动，左右反转授权只作用于选中的分支。尺寸用父对象设置。这是信号估计，分离程度取决于原始录音。选用该拓扑共占三条对象轨。

`dsp decorrelate` 在拆分后对两条分支分别做全通处理。立体声对象处理左右两路，`mid_side_split` 处理正负 Side，`direct_ambience` 处理环境声。单声道对象增加两个宽度对象。`--strength` 大于 0 且不超过 1，`--off` 清除设置。已编号的 `directional_split` 组件可以独立发送到 Aux，直接在该拓扑上启用去相关会报错。

`scene tail` 的延尾单位为工程帧。延长两秒时，48 kHz 工程用 96000，44.1 kHz 工程用 88200。曲首淡入范围为 1–5 ms，曲尾淡出为 5–50 ms，三个选项都可以单独设置，零表示关闭。源、冻结分轨、分解和前方残差仍为原长。从混音起，静音输入继续驱动效果器及检测器，延长后的最后一帧才是交付终点。未设置延尾时不会自动延长。

**混响与延迟**

- `aux delay` 任选 `--delay-ms` 或 `--division`。后者按冻结拍点计算，四分音符为一拍，`1/4D` 为一拍半。至少需要两个递增拍点。首尾区间沿用最近的已知拍速，不向曲式表写入新拍点。
- 多次回声用 `--taps taps.json` 替代单个抽头参数。每个抽头有自己的返回对象，位置满足既有空间校验。下例可用 `mremix aux delay tail.json --aux taps --object vocal:direct --taps taps.json -o taps-scene.json` 加载。
- `aux reverb` 默认使用八条延迟线的 FDN，返回到水平方向四点和高度层四点。可用 `--positions positions.json` 指定 1–8 个坐标，文件是 XYZ 数组的列表。预延迟 0–2000 ms、衰减 50–60000 ms、阻尼 0–0.99、扩散 0–1。
- 卷积混响用 `mremix aux reverb tail.json --aux room --object vocal --ir room.wav -o hall.json`。IR 使用 WAV。异率 IR 在导入时通过 Python soxr VHQ 转换一次，在输出场景旁生成 `hall.ir.wav`（文件名由场景名替换扩展名得到）。转换前会在末个有效抽头后按需补零，以保留滤波器尾部，转换后的 IR 可能略长。导入时只写入确定性的浮点 WAV，预检和正式导入使用相同的摘要。原件不变，转换参数和摘要写入场景，实际使用的 WAV 随归档保存。同率 IR 直接引用。每个声道按文件顺序对应一个返回坐标。省略位置文件时依次取默认位置，超过八路须显式提供。IR 与 FDN 参数互斥。IR 自带的前导静音会保留。
- 独立湿声对象与原对象、前方残差共用 118 个对象的上限。监听房间响应、耳机 HRTF 和个人校正不会烘焙到 ADM。

```json
[
  {"ms": 125, "xyz": [-1, -1, 0], "gain_db": -6, "highpass_hz": 200},
  {"division": "1/4D", "xyz": [1, -1, 0.5], "gain_db": -9, "lowpass_hz": 5000}
]
```

**发送和独听**

整轨发送在声部自身 DSP 之后、进入编组之前取信号。默认跟随增益自动化，加 `--pre` 时从推子前取信号。编组用 `--bus` 指定，成员信号经过组处理后相加。编组没有独立推子，两种发送位置在这里相同。拆分子对象的推子前后以自身增益为界。父轨发送包含完整声部。

每条发送先将来源声道取平均，再按发送电平汇入单声道效果输入。反相关的左右分量可能相消。默认发送为 −6 dB。用 `aux send --off` 移除指定发送，`aux remove` 删除母线。用 `aux automate` 控制发送或从 1 编号的返回。关闭发送允许既有回声继续衰减，关闭返回则让该路湿声淡出。Aux 自动化和返回移动可用 `--sample` 或 `--at` 定位到创作延尾内，段落、拍点和小节仍取自冻结源。

```sh
mremix preview space-fx.json --solo vocal:direct --renderer triple-balance -o dry.wav
mremix preview space-fx.json --solo vocal:direct --with-effects --renderer triple-balance -o wet.wav
mremix preview space-fx.json --solo hall --renderer triple-balance -o hall-only.wav
```

独听默认保留声部 DSP，关闭 Aux 返回。`--with-effects` 只加入所选来源产生的湿声，独听子对象时不带整轨发送。独听 Aux 只听母线返回。临时静音同时去掉该声部的推子前和推子后发送。侧链触发与联动检测沿用原规则。

### 6. 母带和 QC

需要审阅后再调整时，单独运行 `master analyze`。已定稿的场景可在编译时用 `--probe-report` 一起导出预检，省去一次整曲探测。

```sh
mremix compile remix_spec.json --work-dir "$MREMIX_WORK_DIR" --peak-hotspots 10 \
  -o master.adm.wav --report build.json --probe-report initial.json
mremix qc master.adm.wav --build-report build.json --timeline --peak-hotspots 10 -o qc.json
```

`initial.json` 与同一输入和参数的独立预检使用相同结构，保留候选复测前的 `measurements`、`gain`、`processing` 和 `resources`。最终增益看构建报告。复测未达标时保留候选和报告，不能导出配方。执行出错时，编译按原有机制清理暂存并尽力回滚。验收与配方仍只使用构建报告、独立 QC 报告和实际母版。

需要分步检查增益时，在另一个空输出目录执行下列命令。

```sh
mremix master analyze mix.json --json
mremix master gain mix.json --target=-18.5 --ceiling=-1.2 --json
mremix spec validate mix.json -o remix_spec.json
mremix compile remix_spec.json -o master.adm.wav --report build.json
mremix qc master.adm.wav --spec remix_spec.json --build-report build.json -o qc.json
mremix render master.adm.wav --renderer triple-balance -o rendered.wav
mremix meter rendered.wav --json
```

`master eq` 编辑联动全频链。`master limit mix.json -o limited.json` 开启可选共享限幅，默认前瞻 5 ms，限制 2.5 dB。探测命令返回求解值，编译时可以显式指定目标和上限。使用覆盖值后，后续 QC 应以构建报告为准，或传与实际生效值一致的规格。

- 固定 7.1.2 床，前方残差占两个对象，对象总数上限为 118。独立 LFE 位于第 4 轨。输出 Standard BW64 ADM，48 kHz、24 位，无 DBMD。通过 MacinFormat 严格读回。
- 构建时探测两路 7.1.4 和两路双耳。以较响的扬声器输出确定目标增益，最差单轨或渲染峰值约束所有声道。旧版共享限幅基于可定位的源峰值，无法归因的过峰回退静态增益。每次从未量化的场景写出，最多三次。省略 `--report` 时自动写出与母版同目录的 `master.adm.build.json`。
- `qc` 从冻结资料独立重建，读取实际交付字节，重新测量 triple-balance、ear、room-binaural、saf-binaural，关闭后端限峰，包含尾声。对照包括 ROOM 原始 L/R、各端零提取和成品仅静音 LFE 的副本。每路真峰值不得超过 −1.0 dBTP。渲染感知模式还必须满足项目设置的更严格上限。响度、相位和带外能量等警告供排查。重混相对原曲的变化只作描述。
- 配齐[回测工具](#外部工具)后可追加 `--verify-codecs apac,cluster`。macOS 的 APAC 路径请求 7.1.4、2048 kbps，关闭 DRC。聚类预算为 15 个空间元素。可选的 `ac4` 路径通过外部适配器编码聚类副本，再用 `macinac4` 独立解码并渲染。各项附加回测的峰值上限为 −0.5 dBTP。
- 预览或完整渲染的浮点文件没有自动峰值保护。监听前查看电平。

#### 时间线、折混与等响比较

```sh
mremix analyze space-fx.json --timeline -o mix-time.json
mremix compile space-fx.json -o release.adm.wav
mremix qc release.adm.wav --timeline -o release-qc.json
mremix render release.adm.wav --match-lufs -18 -o listen.wav
mremix analyze listen.wav --timeline -o listen-time.json
mremix compare dry.wav wet.wav --match-lufs --export-a a.wav --export-b b.wav \
  --export-delta difference.wav -o comparison.json
```

- `analyze scene.json --timeline` 单独调用一次 `triple-balance`，包含主母线 DSP，恢复探测预衰减。该时点尚未应用最终软削峰、母带增益和限幅。普通场景分析与配方重放仍然无需渲染器。
- `qc --timeline` 复用交付文件的实际渲染。查看 `measurements.paths.triple-balance.timeline`，与混音报告中的 `timeline` 对照。普通 WAV 可直接计量已知声道布局。报告将创作延尾和额外渲染尾声分开。
- 约每 100 ms 记录 400 ms 瞬时响度、3 s 短时响度、峰值与短时响度差 PSR 及峰均比。统计最小、最大和 5%、50%、95% 分位数。有效段落输出综合响度、真峰值、DR 和按 20、250、6000、20000 Hz 边界统计的功率占比。无有效读数时字段为 `null`，不足 3 秒的段落不计算 DR。
- `preview` 和 `render` 的 `--match-lufs -18` 只调整当次试听片段。查看 `audition_gain_db` 和 `audition.before`、`audition.after`。浮点 WAV 达到指定响度后即使超过 0 dBTP 也只在 `audition.warnings` 告警，播放或转定点时可能削波。不会自动限幅或回写场景。
- `compare` 的 `--match-lufs` 是开关。把较响的一份降至较安静一份的响度。副本默认写到差值文件所在目录，其次为报告输出 `-o` 的目录，最后为当前目录，文件名为 `A.matched.wav` 和 `B.matched.wav`。可用 `--export-a`、`--export-b` 指定路径。`--export-delta` 写出 B 减 A，保留实际幅度。长度或声道布局不同会拒绝比较，无法测量有效响度时拒绝匹配。

**质检报告**

逐声道动态保存在 `measurements.tracks`（ADM 床和对象）、`measurements.paths.<端>`、`measurements.downmix.<布局>` 及可选的 `codecs.<名称>.meter`。每个 `channels[i]` 都给出 `label`、`dr_db` 和 `rms_3s`。渲染和折混保留 `dr.drDb` 整曲值。ADM 按原始轨序报告，床之后使用对象名，不把对象轨当作扬声器计算整曲 DR。

`dr_db` 取自 mdrmeter 的实际通道测量，静音或无法测量时为 `null`，有效的 0 dB 保留。`rms_3s` 从首帧起按 3 秒完整非重叠块计算 RMS，记录总块数和高于 −100 dBFS 的有效块数。在有效块的 dBFS 值上做线性分位数插值，`span_db` 为 P90 减 P10，有效块不足两个时为空。留白长度可结合有效块数和时间线判断。

`measurements.paths` 的两路 7.1.4 结果包含 `soundfield`（含显式 `center_fraction` 与 `lr_fraction`）。`triple-balance` 另输出全曲与分段的 `center_dominance`，并在 `deltas.imaging` 对比原曲与 `triple-balance` 2.0 折混在 ≥ 200 Hz 的逐 0.5 s 侧向占比（`Side%`）和左右声级差（`ILD`）。每窗用镜像延拓计算频谱，保留窗边瞬态。段落内至少有 4 个有效窗、原曲 `p95 |ILD|` ≥ 2 dB 时，保留率低于 70% 即可独立触发声像告警。全频声道功率占比漂移的检测不受有效窗数量限制。`--verify-codecs` 回测另在 `codecs.<name>.imaging` 记录编码前后 7.1.4 的声像保真与声道功率漂移。前后比单列侧环绕，左右偏移正值表示偏右，中置不参与偏移计算。LFE 单列。分母为零时返回 `null`。

`measurements.downmix` 从 `triple-balance` 派生 5.1、2.0 和 Mono，记录 `matrix_version`、输入顺序、各输出的系数、响度差和真峰值。项目矩阵 `mremix-714-v1` 将前方高度以约 0.707 倍折入同侧前方，后方高度、侧环绕和后环绕各以约 0.707 倍合入同侧环绕。5.1 保留 LFE。立体声折算采用 [ITU-R BS.775-4 附录 4 表 2](https://www.itu.int/dms_pubrec/itu-r/rec/bs/R-REC-BS.775-4-202212-I%21%21PDF-E.pdf#page=10) 的 3/2 到 2/0 系数，排除 LFE。Mono 取左右平均。设备实际采用的高度折算可能不同。

| 告警 | 触发条件 |
| --- | --- |
| `downmix_peak` | 折混真峰值超过项目上限。报告布局、声道、时间和超出幅度 |
| `low_end_phase_warning` | 双耳或立体声折混在 20–80 或 80–250 Hz 的有效相关系数低于 0.2 |
| `mono_fold_cancellation` | 逐 1/3 倍频程比较单声道功率与左右平均功率，衰减超过 3 dB |
| `lfe_crossover_above_lowpass` | 显式互补分频点高于 LFE 母线低通 |
| `lfe_crossover_near_lowpass` | 历史双低通重放中，LR4 互补分频点在母线低通的 (75%, 100%] 区间内 |
| `lfe_mixed_send_phase` | 互补分频与普通发送在 25–80 Hz 存在显著净相消（`sum_delta_db < -0.5`）或历史混合路由，需复核相对相位和合路功率 |
| `lfe_low_dr` | 两路必测 7.1.4 各自检查。启用 LFE 且有有效块时，LFE DR < 8 dB 或比同路整曲 DR 低超过 3 dB。仅提示复听 |
| `hard_center_dominance` | `triple-balance` 全曲硬中置 `C` 占比超 32%，或任一 ≥ 2 s 有效段落超 50% |
| `stereo_imaging_collapse` | 原曲与 `triple-balance` 2.0 折混在 ≥ 200 Hz 出现全曲/分段侧向能量或 `p95 \|ILD\|` 明显衰减，或连续/高频坍缩窗口 |
| `codec_imaging_collapse` | `--verify-codecs` 编解码回测出现明显侧向/`ILD` 衰减或单声道功率占比漂移超 10% |

`band_correlation` 的其余三段为 250–1000、1000–6000 和 6000–20000 Hz。以上告警用于诊断，不改变母带增益或配方导出条件。ADM 和四路必测渲染的峰值违规仍会阻止交付。

#### 过峰定位

`master analyze`、`master gain`、`compile` 和 `qc` 可加 `--peak-hotspots N`（1–1000）。查看测量项内的 `peak_hotspots.paths`，每路按项目上限筛选最严重的 N 个事件，间隔至少 50 ms。探测值已还原预衰减。新模式另在构建报告的 `probe.projected_peak_hotspots` 中保留按目标响度预测的过峰（对 `master analyze` 和 `master gain` 则查看 `measurements.projected_peak_hotspots`），即使成品已经完全达标也能追查限幅原因。声道和采样从零起算，`phase_4x` 表示采样间的四分之一帧。校准后的 `source` 为推定源时间窗，尾声无法定位时标为 `unresolved`。对象按源时刻前后各 5 ms 的母带前 RMS 排序，仅供排查，无法由该排名推出渲染贡献百分比。

#### 渲染感知共享限幅

`mremix master limit mix.json --mode render_aware_tp --fast-release-ms 25 --release-ms 160 --max-reduction 2.5 -o limited.json` 启用新模式。快慢释放时间范围为 0.1–2000 ms，快释不能长于慢释。缺省旧场景继续使用原始源采样峰限幅。用 `--off` 关闭。

`master analyze` 返回初估，`master gain` 和 `compile` 共用最多四轮 S24 写出与四路实测。新版严格遵守生效的 `--ceiling`，达到局部衰减限额后保留原包络，仅对剩余缺口和安全余量下调静态增益。无法定位到源轨的尾声用静态修正。查看 `attempts` 中的 `static_reduction_db`、`max_gr_db`、`loudness_delta_lu` 和 `remaining_excess_db`。四轮后仍超限返回 1，不能导出配方。独立 QC 使用构建报告中的上限，离线重放按记录的数值重建包络。

在 `master limit` 中显式加入 `--soft-clip-db 1.5` 可在共享增益前启用 4 倍过采样软削峰。参数控制最大衰减（0.01–12 dB，0 关闭），默认起点为该值的负值，支持 `--clip-threshold-db -2 --clip-knee-db 1`。重新设置最大衰减时恢复默认起点和 1 dB 拐点。仅处理超过起点的非线性差值。效果进入母带与最终重放，普通预览和 `--until mix` 保留母带前信号。

#### 从对象处理到独立 QC

以下示例沿用前面的 `mix.json` 和声部名称，每步使用独立的新文件。先检查母带前场景，再提交到四路渲染。初次探测不计入后续四轮候选复测。

```sh
mremix dsp eq mix.json --object lead_back_vocals --filter highpass --frequency 70 --slope 24 --phase linear --channel-mode side -o hp.json
mremix dsp compressor hp.json --object six_stem_bass --sidechain drums_kick --sidechain-tap post_dsp --detector rms --knee-db 4 --lookahead-ms 3 --auto-release --mix 0.7 -o keyed.json
mremix master limit keyed.json --mode render_aware_tp --max-reduction 2.5 --fast-release-ms 25 --release-ms 160 -o limited.json
mremix master analyze limited.json --peak-hotspots 8 --json
mremix compile limited.json --ceiling=-1.2 --peak-hotspots 8 -o delivery.adm.wav --report delivery.build.json
mremix qc delivery.adm.wav --build-report delivery.build.json -o delivery.qc.json
mremix recipe export delivery.adm.wav --build-report delivery.build.json --qc-report delivery.qc.json -o delivery.recipe.json
mremix run delivery.recipe.json --offline -o delivery.rebuilt.wav
```

例如，目标电平下的预测峰值为 +2.5 dBTP，上限为 −1.2 dBTP 时需要衰减 3.7 dB。计入 0.15 dB 余量后，4 dB 的局部额度可覆盖该峰。2.5 dB 额度还需约 1.35 dB 的静态衰减。实际结果以量化后独立测量为准。

### 7. 最终配方、离线重放与归档

```sh
mremix recipe export master.adm.wav --build-report build.json --qc-report qc.json -o recipe.json
mremix recipe validate recipe.json
mremix recipe inspect recipe.json
mremix run recipe.json --offline -o rebuilt.adm.wav
mremix verify rebuilt.adm.wav --recipe recipe.json
mremix run recipe.json --until mix -o objects.wav
mremix archive recipe.json --master master.adm.wav --build-report build.json \
  --qc-report qc.json -o release.zip
mremix verify release.zip
```

`recipe export` 核对通过的成品和两份相互绑定的报告。v2 配方保留生效的对象、路由、DSP、低频、增益、限幅关键数据、量化种子、执行版本和资源摘要。分轨树、原始输入和模型指纹由哈希绑定的冻结清单给出。没有主观评价字段。可用 `recipe diff A.json B.json` 查字段差异。

`run` 和 `replay` 等价。默认执行到 ADM 并比较文件与 PCM 哈希。用 `--manifest PATH` 重定位冻结资料，哈希仍须相同。检查中间结果时，`--until source|stems|decompose|residual|mix|lfe|master|adm` 分别提供工作源、入选声部目录、分解目录、前方残差、母带前对象及末列 LFE、母带前 LFE、施加共享增益后的浮点轨或最终母版。只对完整重放签发逐字节验证结果。

历史 M0 的 `recipe.json` 与同目录 `scene.json` 用专用适配器处理。单目标和多声部均可执行，需保留锁定 Python 环境及 `mremix-scene`。跨目录工程须显式传入原 `--manifest`。旧配方支持 source、stems、mix 和 adm，不自动提升旧分轨的准入状态。

`archive` 打包 v2 配方、最终母版、冻结工作源与分轨、相应清单、两份报告和实际引用的卷积 IR。IR 按 SHA-256 去重并放在 `frozen/ir/`。文件内容及声道分配参与校验，重定位不改变场景哈希。验包同时检查配方要求的 IR 是否存在。另附文件哈希表，重新读取压缩包核验后才安装输出。移到新目录后解压即可重放。若构建报告内的原相对路径失效，复测时加 `--manifest frozen/stems_manifest.json`。

## 文件与进程约定

- `--json` 产生单个紧凑 JSON 结果。进度和诊断使用 stderr。`--report FILE` 写入技术结果，`--dry-run` 不安装输出，`--offline` 禁止下载。可用 `--input` 代替单个位置输入。所有路径都可以使用中文或空格，shell 中须加引号。
- 退出码 0 表示执行成功。compile 的 candidate_passed 仍需独立 QC。退出码 1 表示已完成复测却违反工程硬条件，保留报告。退出码 2 表示输入、资源、身份或执行条件有误，无法据此签发通过。
- 除显式文件输出外，参考渲染和临时工作文件随命令清理。显式会话缓存可先用 `mremix clean --work-dir DIR` 估算，再加 `--apply` 删除。它只处理具有匹配索引和哈希的分解及 DSP 缓存。用户另存的 WAV、母版、模型、冻结分轨不会由 clean 删除。
- 全局选项 `--jobs N` 接受正整数，限制单次 mremix 调用同时派发的计算或渲染任务数。省略时按可用核心、任务大小、内存余量和渲染工作卷空间决定并发度。设为 `1` 可按顺序执行。手动指定更高上限仍受资源约束。外部渲染器与模型各自管理内部线程。
- 每轮渲染完成后按固定顺序收集结果，再决定是否重测。默认在小于 16 个可用核心的机器上最多同时派发两路渲染，双耳后端依次执行。macOS 和 Linux 可估算内存余量，缺少资源信息时保守回到串行。分轨模型仍按指定顺序推理，独立轨道的计量可并发。
- `decompose` 和后续混音显式使用同一 `--work-dir` 时，可以复用首次分解。支持硬链接的同一卷上，导出的 WAV 与缓存链接共享数据。请将导出视为只读素材，原地修改会触发校验失败。跨卷或文件系统不支持硬链接时，混音照常计算。清理缓存只删除工作目录中的链接。空间提取组使用独立的缓存键。
