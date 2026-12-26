# 阶段 7：四端独立 QC、声像门禁与离线重放归档

本阶段对最终交付的 **Standard BW64 ADM** 执行完全独立的字节级质检、可选编解码/聚类回测、v2 配方导出、逐字节离线重放与自包含归档。

> **红线**：`mremix qc` 必须直接针对最终交付的 **Standard BW64 ADM** 运行，严禁把临时转换的 RF64+DBMD 文件冒充母版输入。

---

## 1. 运行独立四端 QC（含时间线、过峰与编解码回测）

下例适用于 macOS，需 `mradm formats` 显示支持 APAC，并安装 `mapac` 和 `cluster_master`。仅具备聚类工具时改用 `--verify-codecs cluster`。只做四端 QC 时删去整行 `--verify-codecs`。

```sh
mremix qc master.adm.wav \
  --build-report master.build.json \
  --timeline --peak-hotspots 10 \
  --verify-codecs apac,cluster \
  --hrtf-from macindecode --work-dir "$WORK" \
  -o master.qc.json
```

- 必测四路渲染：`triple-balance`（7.1.4）、`ear`（7.1.4）、`room-binaural`（个人多距 HRIR）、`saf-binaural`（个人 SOFA），全部关闭后端限峰并包含完整尾声。
- `--verify-codecs` 可组合使用 `apac`（仅 macOS，7.1.4 / 2048 kbps / DRC off）、`cluster`（15 空间元素聚类预算）和 `ac4`（需自备编码适配器）。附加回测的真峰值硬上限为 **−0.5 dBTP**。

### 一键汇总 QC 与编译报告

直接用内置脚本打印关键指标与所有违例/告警：

```sh
python3 scripts/qc_summary.py master.qc.json master.build.json
```

按轨序对照 ADM 床与对象、四端渲染、折混以及已执行的编码回测。摘要文本和 `--json` 均列出全部声道的 DR、3 秒 RMS 跨度、RMS 和真峰值。表格序号从 1 开始，JSON 的 `index` 从 0 开始。LFE 位于 ADM 和 7.1.4 的第 4 行。旧报告只有整曲 DR，需重跑独立 QC 才能补齐明细。

3 秒 RMS 跨度取完整、不重叠且高于 −100 dBFS 的块，按 dBFS 计算 P90 − P10。少于两个有效块时显示 `n/a`。留白和持续低音都可能符合编曲意图，结合段落而非单个数字判断。

---

## 2. 必须逐项核对的 QC 门禁与告警清单

### 硬违例（`violations` 必须为空，否则退出码 `1`、禁止导出配方）
- `peak`：ADM 任意单轨或四路必测渲染任意通道超过项目真峰值上限（硬底线 `-1.0` dBTP，在 `render_aware_tp` 下严格按 `--ceiling`）。
- `codec_peak`：`--verify-codecs` 回测任意通道超过 `-0.5` dBTP。

### 核心诊断告警（`warnings` 应清零或有明确艺术理由）

| 告警代码 | 触发含义 | 排查方向 |
| --- | --- | --- |
| `hard_center_dominance` | `triple-balance` 全曲硬中置 `C` 占比 > 32%，或任一 ≥ 2 s 有效段落 > 50% | 仅当**宽幅左右声像元素**被误压入中置时属于坍缩：排查是否滥用了 `directional_mono` / `center_mid` 并恢复 `stereo_pair`；若系中央主奏/独奏乐器自然占比，同时核对 `deltas.imaging` 确认左右声像未被吞噬 |
| `stereo_imaging_collapse` | 原曲 vs `triple-balance` 2.0 折混（≥ 200 Hz）出现显著 `side_retention` / `ild_retention` 衰减或连续坍缩窗口 | 查看 `deltas.imaging.hotspots` 时间段，恢复宽立体声拓扑或用 `object extract --select` 跳过居中候选 |
| `codec_imaging_collapse` | `apac` / `cluster` / `ac4` 回测出现显著声像衰减或单声道功率占比漂移 > 10% | 精简 `aux reverb` 至 4 路对称返回、清理无意义微抖动斜坡，让 `cluster_master --budget 15` 保留率达 98%+ |
| `downmix_peak` | `triple-balance` 派生的 5.1 / 2.0 / Mono 折混超过项目峰值上限 | 下调 `--ceiling` 或检查对应折混过峰时段对象叠加 |
| `low_end_phase_warning` | 双耳或 2.0 折混在 20–80 Hz 或 80–250 Hz 相关性 < 0.2 | 检查 LFE 极性/延时（`lfe align`）及低频声部相位对齐 |
| `check_lfe_phase` | 开关 LFE 对比中双耳高相干频点相位差 > 45° | 回到阶段 5 复测 `lfe align` 与 `lfe phase` |
| `mono_fold_cancellation` | 单声道折混逐 1/3 倍频程相对左右平均衰减 > 3 dB | 检查去相关强度过高、过度反相扩宽或左右延迟过大 |
| `lfe_crossover_above_lowpass` | 显式互补分频点高于 LFE 母线低通 | 核对 LFE 分频点与母线低通是否匹配 |
| `lfe_crossover_near_lowpass` | 历史双低通重放中 LR4 互补分频点位于母线低通的 (75%, 100%] | 新场景已改为单级低通；若复核旧配方可检查两级低通合计衰减 |
| `lfe_mixed_send_phase` | 互补分频与普通发送在 25–80 Hz 出现显著净相消（`sum_delta_db < -0.5`） | 按来源查看 `crossover_mode`、`correlation` 和 `sum_delta_db`，用场景 `lfe analyze --section` 核对重拍 |
| `lfe_low_dr` | 有有效块的 7.1.4 LFE DR < 8 dB 或低于同端整曲 DR 超过 3 dB | 对照底鼓起音、贝斯持续音、侧链和段落留白，勿为抬高 DR 强行静音 |
| `speaker_loudness` | 7.1.4 扬声器综合响度落在 `[-20, -18]` LUFS 之外 | 核对 `--target` 与 `static_reduction_db` 是否合理 |

### 关键空间与动态健康核查（`violations` 为空仍须逐项复核）

1. **物理中置锚定 vs 坍缩（`measurements.paths.triple-balance.soundfield`）**：
   - `center_fraction`：**严禁在存在中央主唱或中央主奏乐器（如居中大三角钢琴、中央独奏）时将物理 `C` 放到 `0%` 或近静音**——物理中置空洞与把左右宽幅声像误压成硬中置坍缩同等不合格。按编制判断合理占比：无中央独奏的宽乐队混音常见 **8%–15%**；有明确中央主奏/强人声核心且两翼宽幅未坍缩的作品，**15%–28%** 同样属于健康物理结像。
   - `front_rear_ratio`：健康 3D 混音约 **8–12**（若 > 16 往往说明后场空虚）；
   - `height_fraction`：通常 **6%–16%**（随编曲空间深度而定，天空层有呼吸感又不抢主干）；
   - `lr_skew`：接近 `0`（除非艺术刻意偏置）。
2. **多声道 vs 双耳动态一致性（禁止动态倒挂）**：
   - 核对 7.1.4 扬声器（`triple-balance` / `ear`）与双耳（`room-binaural` / `saf-binaural`）的 DR：**正常解耦的多声道混音，7.1.4 扬声器 DR 应高于或至少不显著低于双耳 DR**。
   - 若多声道 DR 明显低于双耳（例如 7.1.4 仅 DR 8–9 而双耳虚高至 DR 11），说明多声道未真正按声部解耦，少数常满载 `stereo_pair` 把压缩砖墙堆死在主通道，而双耳只是靠多路对象与短延迟反射叠加虚撑峰值，必须返工排查声部解耦与段落动态释放。
3. **真峰值目标利用率（`-1.0 dBTP` 是目标而非消极限制）**：
   - 核对 `Max TP` 与 `Loudest 7.1.4`：合规前提是严格 ≤ `-1.0 dBTP`（编码回测 ≤ `-0.5 dBTP`），但**同时应尽量接近 `-1.0 dBTP` 目标**（实操常见 `-1.0` ~ `-1.25 dBTP`）。若四端最高真峰值仍远低于 `-2.5 dBTP` 且 `Max GR ≈ 0 dB`，说明浪费了可观的动态或响度空间，应优先检查响度目标（贴近 `-18.0 LUFS`）与混音动态反差。

> 另可在 `measurements.paths.triple-balance.timeline` 对照阶段 6 的 `pre_master_timeline.json`，逐段检查综合响度、DR、PSR 与 4 频带功率占比变化。

---

## 3. 配方导出、逐字节离线重放与归档验包

只有当 `qc.status == "passed"` 且声像/听感均达标后，才导出最终 v2 配方：

```sh
# 1) 导出并校验 v2 配方（自动绑定 master.adm.wav、build.json 与 qc.json 哈希）
mremix recipe export master.adm.wav \
  --build-report master.build.json \
  --qc-report master.qc.json \
  -o release.recipe.json
mremix recipe validate release.recipe.json
mremix recipe inspect release.recipe.json

# 2) 独立离线逐字节重放验证（无需模型推理 / Apollo / 渲染器）
mremix run release.recipe.json --offline -o rebuilt.adm.wav
mremix verify rebuilt.adm.wav --recipe release.recipe.json
# 验证通过（ADM SHA-256 逐字节一致）后即可删除 rebuilt.adm.wav

# 3) 打包自包含归档（自动打包冻结工作源/分轨、清单、IR、配方、两份报告与母版）
mremix archive release.recipe.json \
  --master master.adm.wav \
  --build-report master.build.json \
  --qc-report master.qc.json \
  -o release.zip
mremix verify release.zip
```

### 中间产物排查与版本对比技巧
- **多版本对比**：`mremix recipe diff v1.recipe.json v2.recipe.json` 精准查看两次迭代的参数差异。
- **阶段切片重放**：`mremix run release.recipe.json --offline --until <stage> -o <out>`，其中 `<stage>` 可选 `source|stems|decompose|residual|mix|lfe|master|adm`，便于单独抽查母带前对象（`mix`）或施加共享增益后的浮点轨（`master`）。
- **跨目录重放归档**：解压 `release.zip` 到任意新目录后，若原相对路径失效，传 `--manifest frozen/stems_manifest.json` 即可在离线环境复现一模一样的字节。
- **清理显式会话缓存**：先估算再执行删除（不会误删用户 WAV、母版、模型或冻结分轨）：

```sh
mremix clean --work-dir "$WORK"
mremix clean --work-dir "$WORK" --apply
```

### 后续多端编码交付提示
本仓库输出的 Standard BW64 ADM 为标准纯净母版。如需其他分发格式，请自备编码器及其使用许可，本仓库不提供这些步骤。编码时不要修改或覆盖此母版。

缺少 AC-4 编码适配器时请从回测列表中去掉 `ac4`。各项回测的依赖和工具来源见 [CLI 使用手册](../../../../docs/CLI.md#外部工具)。

---

## 4. 可选：同步混音师评论轨（TTML / 带结束时间戳格式）

当用户要求为成品撰写同步时间轴的混音师评论轨（以歌词文件形式随曲播放）时，按以下规范生成：

1. **格式优先级（必须带明确结束时间）**：
   - **首选标准 TTML（`.ttml`）**：采用 UTF-8 XML、`itunes:timing="Line"`、`<body dur="MM:SS.mmm">`、按曲式划分 `<div begin="..." end="..." itunes:songPart="...">`（`Intro` / `Verse` / `Chorus` / `Bridge` / `Instrumental` / `Outro`），每条评论使用 `<p begin="MM:SS.mmm" end="MM:SS.mmm" ttm:agent="v1" itunes:key="L1">...</p>`。
   - **次选格式**：若目标播放器不支持 TTML，至少选用能明确表达结束时间的格式（如 **SRT**、带行尾结束时间戳的增强 LRC，或含熄灭空时间戳行的 LRC），**避免只写开始时间戳而无结束时间**。
2. **时间轴严格对齐与校验**：
   - 所有节点从实际工程文件提取（`structure.json` 段落起止、`spec.json` 的对象 `moves`、动态提取组 `spatial`、LFE `silent`/`levels`/`synth`、Aux 断湿点与含 `tail_padding_samples` 的成品总时长），禁止估算或虚构时间点。
   - 落盘前校验 XML 合法性（若为 TTML）、每条 `begin < end`、相邻条目无重叠（段内建议留约 `0.15–0.25 s` 呼吸间隙）、所有条目落在所属 `<div>` 与成品总时长范围内。
3. **内容口径与命名规范**：
   - 兼顾听感导览与真实空间/动态/声学编排（如物理中置锚定、高空与环绕轨迹、断湿骤停、LFE 互补分频与段落起伏、母带动态释放）；每条长度精炼、便于播放器实时扫读。
   - **不写内部质检告警措辞**（不要出现“零告警”“0 Violations · 0 Warnings”等工程门禁汇报语句），也不包含本机路径或环境信息。
   - **文件命名（严格同名挂载）**：主文件名须与对应成品音频**逐字符完全一致**（完整保留括号、空格、版本后缀与格式标识），仅将扩展名替换为 `.ttml`（或次选的 `.srt` / `.lrc`），例如 `<track_basename>.<audio_ext>` 对应 `<track_basename>.ttml`。**严禁额外追加 `_commentary`、`_评论轨` 等后缀**，避免播放器无法自动匹配加载。
   - **多副本并行交付**：若同一母版输出多份不同封装或码率的成品音频，须在成品所在目录为**每一份音频各自提供一份严格同名的 `.ttml` 副本**（归档目录保留一份主副本即可）。
   - **文件内元数据命名**：TTML `<ttm:title>` 统一写为 `<曲名> [Atmos 混音评论轨]`（多轮版本可标为 `[Atmos V<N> 混音评论轨]`），`<ttm:desc>` 写为 `<艺人> — <专辑> · Dolby Atmos / 7.1.4 空间重混实时评论轨`。
