---
name: mremix
description: >-
  MacinRemix-Atmos-Core (`mremix`) 离线全景声（Dolby Atmos / Standard BW64 ADM）对象重混工具的端到端操作技能。
  当用户需要使用 `mremix` 对歌曲进行先验理解与分段审听、工作源预处理与 AR 去削波、分层分轨与串音净化、
  Apollo 单轨修复、冻结与 HPSS 分解、3D 空间编排（防硬中置坍缩、directional_mono/split、object extract、360° 绕头轨迹）、
  DSP/侧链/自动化/独立 LFE/空间效果、母带预削峰与渲染感知限幅编译、四端独立 QC、编解码回测、
  配方导出与逐字节离线重放归档时使用此 skill。
---

# `mremix` 全景声对象重混工作流

`mremix` 是确定性、分步可逆的离线对象重混工具。每条编辑命令接收旧场景 JSON、输出新场景 JSON，并把测量和试听交还给调用者；直到成品通过独立四端 QC 后，再导出 v2 配方以支持从冻结 PCM 逐字节重放。

## 核心心智与硬性纪律

1. **先懂歌，再动刀（强制阶段 0）**：严禁只凭曲名、流派标签或全局响度指标盲选分轨模型与空间坐标。必须先结合曲目先验信息、全曲约 40 s 分段立体声审听与客观基线测量，形成重混蓝图后再进入分轨与编排。
2. **输出独占、绝不静默覆盖**：所有 `-o` 文件与目录均为独占创建，重跑失败步骤前须显式删除残留半成品；中间工程与素材始终放在 `$MREMIX_WORK_DIR` 等仓库外路径（不要写入 git 仓库），且 `--work-dir DIR` 须先 `mkdir -p`。
3. **工程默认保留 44.1 或 48 kHz，混音完成后、母带处理前统一到 48 kHz。只交付纯净 48 kHz Standard BW64 ADM**：固定 7.1.2 全频床静音、独立 LFE 在第 4 轨、对象总数 ≤ 118（含 2 路前方残差与所有 Aux 返回）、无 DBMD、不向 ADM 烘焙个人耳机校正、头部追踪或人工监听房间混响。
4. **退出码语义**：
   - `0`：执行成功（注意 `compile` 的 `candidate_passed` 仍须经独立 `qc` 签发）；
   - `1`：已完成复测但违反工程硬条件（如真峰值超限），报告已保留供排查；
   - `2`：输入、依赖资源、文件哈希或前提条件有误，无法签发通过。
5. **通用全局开关**：`--json`（紧凑 JSON 输出到 stdout，进度走 stderr）、`--dry-run`（仅校验不落盘）、`--offline`（禁止下载）、`--report FILE`、`--work-dir DIR`（跨命令复用分解与 DSP 缓存）。含中文或空格路径须加引号。
6. **编译前清场**：`compile` 前必须清除场景里的临时 `object solo` / `object mute`；成品静音须用 `automation --off` 或 `lfe automate --silent`。
7. **仓库与历史脱敏**：严禁将本机绝对路径与用户名、个人外置卷名、商业曲目/艺人信息、私有分发编码流程、凭证密钥或 AI 会话链接写入仓库文件或提交信息，详见 [docs/DEVELOPMENT.md](../../../docs/DEVELOPMENT.md#仓库提交与信息脱敏规范)。

---

## 0 → 7 八阶段闭环与按需文档路由

按以下顺序推进，每个阶段开始前读取对应的参考文档，完成后对照该阶段门禁再进入下一步：

| 阶段 | 目标与核心命令 | 退出门禁 | 详细参考与脚本 |
| --- | --- | --- | --- |
| **0. 歌曲理解** | 收集曲目/编曲先验、~40 s 分段立体声审听、`scan` / `structure`（或 `--from-json`）/ `analyze --timeline --spatial-events`，输出重混蓝图 | 已确认真实配器进出点、段落反差、彩蛋与分轨/空间策略 | [references/song-understanding.md](./references/song-understanding.md) |
| **1. 工作源准备** | `doctor`、`scan`、`resample`、`prepare`（按确认证据执行 AR 去削波 / 去直流 / 次声高通） | 44.1 或 48 kHz 立体声工作源就绪，缺陷已按证据处理且未误伤无削波段 | [references/source-and-stems.md](./references/source-and-stems.md) |
| **2. 分层分轨** | `models verify`、`separate` / `triage`、`stems analyze` / `combine --method subtract` / `restore`（Apollo） | 关键声部串音可控，未把含伴奏泄漏的互补差分误标为纯和声 | [references/source-and-stems.md](./references/source-and-stems.md) |
| **3. 冻结与分解** | `stems freeze`（显式 `--select` 含净化外置轨）、`decompose` / `residual`（常规 Wiener 或 HPSS 双分辨率） | `max_reconstruction_error < 1e-6`，无父子轨/同类模型重复入先验 | [references/source-and-stems.md](./references/source-and-stems.md) |
| **4. 空间编排** | `scene init`、`object split/set/move/extract`、`route`、3D 能量分工与 360° 轨迹密集细分 | 左右声像元素无硬中置坍缩、中央实体乐器有物理 `C` 锚定、单段斜坡无 >1 s 跳变、轨迹在禁区外 | [references/spatial-and-objects.md](./references/spatial-and-objects.md) / [scripts/orbit_trajectory.py](./scripts/orbit_trajectory.py) |
| **5. DSP / LFE / Aux** | `dsp` 链、`post_dsp` 侧链、`automation`、`lfe send/automate/analyze/align`、`aux delay/reverb/automate/move`、`scene tail` | 侧链无环，已复核底鼓起音、LFE 段落反差、留白和相位，稀疏段已切湿声，Aux 适配 15 元素聚类 | [references/dsp-lfe-aux.md](./references/dsp-lfe-aux.md) |
| **6. 母带与编译** | `master eq`、`master limit`（4× 软削峰 + `render_aware_tp`）、`master analyze/gain --peak-hotspots`、`spec validate`、`compile` | 4 轮内收敛、四端与单轨达标且充分利用至 `-1 dBTP` 附近的动态目标净空、无动态塌陷 | [references/mastering.md](./references/mastering.md) |
| **7. QC 与交付** | `qc --timeline --peak-hotspots --verify-codecs`、`recipe export/validate`、`run --offline`、`archive`、`verify` | `violations` 为空、无声像坍缩或物理中置空洞、多声道 DR 不倒挂低于双耳、离线重放逐字节一致 | [references/qc-and-delivery.md](./references/qc-and-delivery.md) / [scripts/qc_summary.py](./scripts/qc_summary.py) |

---

## 环境前置自检（首次会话必跑）

在开始制作前，确认 `mremix` 环境、模型锁与监听资源正常：

```sh
mremix doctor --json
mremix monitor info --hrtf-from macindecode --json
```

关键环境变量（不要硬编码到配方或脚本中，由宿主环境注入）：
- `MREMIX_WORK_DIR`：外置工程与缓存根目录（必须预先存在）
- `MREMIX_MODEL_DIR`：锁定的分轨/修复/曲式模型目录
- `MREMIX_PYTHON`：锁定 Python 3.12 + MLX 或 PyTorch 环境解释器
- `MREMIX_TOOLS`：仓库 `tools/` 目录路径（移动安装位置时指定）
- 可选覆盖：`MREMIX_MRADM`、`MREMIX_MFADM`、`MREMIX_MDRMETER`、`MREMIX_DSEE_COMPAT`、`MREMIX_ROOM`、`MREMIX_MAPAC`、`MREMIX_CLUSTER_MASTER`、`MREMIX_MACINAC4`、`MREMIX_AC4_ENCODER`

分轨与修复（`separate`、`triage`、`stems restore`、`models test`）默认 `--device auto`（支持 `auto|mlx|cuda|rocm|mps|cpu`），无可用加速器时退出码 `2` 停止。只有用户明确允许 CPU 推理时才能使用 `--device cpu` 或 `--device auto --allow-cpu-fallback`。显式设备失败时保留错误，不自动换设备重试。内置 `structure` 仅支持 `--device auto|mlx`；非 MLX 环境或手工标注可直接用 `mremix structure <source.wav> --from-json <annotations.json> -o structure.json` 免推理导入。

## 快速排错与关键红线速查

- **硬中置坍缩 vs 物理中置空洞**：硬中置坍缩仅针对**本身存在左右声像分布的元素**（勿盲信 `directional_mono` 将宽幅主干压成单声道）；但舞台正中存在明确中央实体乐器或主唱时，**必须有物理 `C` 锚定**，严禁为刷 2.0 宽度把中央乐器硬推 `±1.0` 导致 `C% ≈ 0%`，详见 [spatial-and-objects.md](./references/spatial-and-objects.md)。
- **多声道 DR 低于双耳（动态倒挂）**：若 7.1.4（`triple-balance` / `ear`）DR 明显低于双耳，说明多声道未真正解耦、少数宽轨长期堆死在主通道而双耳靠叠加虚撑峰值，须复核分声部解耦与段落动态释放，详见 [qc-and-delivery.md](./references/qc-and-delivery.md)。
- **真峰值 `-1 dBTP` 是目标而非消极限制**：在 `-18 LUFS` 体系下应尽量把动态与瞬态空间用到接近 `-1 dBTP`（如 `-1.0` ~ `-1.25 dBTP`），若四端最高真峰值长期停在 `-3 dBTP` 以下且限幅几乎零工作，说明白白闲置了动态余量或响度过于保守，详见 [mastering.md](./references/mastering.md)。
- **360° 轨迹在渲染器里“起点瞬移”**：不要写单块 >1 s 的长斜坡；用 [orbit_trajectory.py](./scripts/orbit_trajectory.py) 按 512 帧网格细分，默认每步各轴位移不超过 0.05。
- **母带被极窄针尖拉低整曲响度**：不要在 `front` 上硬压常规压缩器；用 `master limit --soft-clip-db` + `--mode render_aware_tp` 并配合 `--peak-hotspots` 溯源，详见 [mastering.md](./references/mastering.md)。
- **编码聚类后声像漂移**：`aux reverb` 用 `--positions` 精简为 4 路对称 3D 返回并减少无意义微抖动斜坡，详见 [dsp-lfe-aux.md](./references/dsp-lfe-aux.md) 与 [qc-and-delivery.md](./references/qc-and-delivery.md)。
- **低频冲击偏弱**。用 `lfe analyze` 分段对照各路发送的相关系数与合路功率变化，核对分频点和母线低通，再检查底鼓、贝斯侧链与段落留白。详见 [dsp-lfe-aux.md](./references/dsp-lfe-aux.md)。
- **同步评论轨（歌词文件）**：当用户要求撰写混音师评论轨时，**首选标准 TTML（`.ttml`，每条带精确 `begin`/`end` 起止时间与曲式 `<div>`）**，次选至少可显式写出结束时间戳的格式（勿只写开始时间）；时间点严格取自工程 `structure.json` / `spec.json`，正文聚焦听感与空间/动态编排，不写“零告警 / 0 Violations”等内部质检措辞，详见 [qc-and-delivery.md](./references/qc-and-delivery.md)。
- 运行 `python3 scripts/qc_summary.py <qc.json> [build.json]` 查看全部声道的 DR、3 秒 RMS 跨度、电平和真峰值，以及声场比例、声像保留率与告警。
