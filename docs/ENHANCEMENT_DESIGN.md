# MacinRemix-Atmos-Core 混音、母带与音频修复增强设计文档

> **交付状态**　P0 和 P1 已实现。P2 已交付亚满刻度削波检测、AR 去削波、Apollo 单轨修复和 HPSS 双分辨率分解，其余内容保留设计规格。第 1 节的原始基线及各节“现状”描述记录提案提出时的行为。实际选项、默认值和限制见 [CLI 使用手册](CLI.md)。
> **适用基线**：`MacinRemix-Atmos-Core` v0.1.0（Rust 2024，48 kHz Standard BW64 ADM，v2 逐字节可重放配方）
>
> **关联生态**：`MacinRender-ADM-Core`（`mradm` / `mfadm` / `mdrmeter`）、`dsee-compat`（DSEE 兼容运行时与原生 `postprocess` 库）、`pymss 2.6.0`（Apple Silicon MLX）

本文档系统规划 `MacinRemix-Atmos-Core` 在**母带限幅、混音 DSP、独立 LFE、音频修复与超分辨率（含 `dsee-compat` / Apollo 集成）、空间编排、分析诊断 QC（含多模态图像与音频协作审听）及工程性能**七大方向的增强与新增能力，明确数据结构兼容边界、算法规格、CLI 约定与分期实施路线。

---

## 目录

1. [架构基线与设计红线](#1-架构基线与设计红线)
2. [分期路线图与模块依赖](#2-分期路线图与模块依赖)
3. [母带限幅与响度引擎升级（P0）](#3-母带限幅与响度引擎升级p0)
4. [核心混音 DSP 升级与 Auto-PDC（P0 / P1）](#4-核心混音-dsp-升级与-auto-pdcp0--p1)
5. [独立 LFE 与低频管理增强（P1）](#5-独立-lfe-与低频管理增强p1)
6. [音频修复、源预处理与音频超分辨率（P1 / P2）](#6-音频修复源预处理与音频超分辨率p1--p2)
   - 6.1（P2） [`scan` 缺陷与带宽截断证据扩展](#61-scan-缺陷与带宽截断证据扩展p2)
   - 6.2（P2） [`dsee-compat` 集成规格（强制 `postprocess` 与自动接缝）](#62-dsee-compat-集成规格强制-postprocess-与自动接缝p2)
   - 6.3（P2） [Apollo 与 AI 超分 / 分轨修复（复用 `dsee-compat postprocess`）](#63-apollo-与-ai-超分--分轨修复复用-dsee-compat-postprocessp2)
   - 6.4（P1 / P2） [经典源修复与分轨去串音工具套件](#64-经典源修复与分轨去串音工具套件p1--p2)
7. [空间音频编排扩展（P1 / P2）](#7-空间音频编排扩展p1--p2)
8. [分析、测量、试听与 QC 诊断工具（P0 / P1 / P2）](#8-分析测量试听与-qc-诊断工具p0--p1--p2)
   - 8.5（P2） [多模态感知分析与听觉审听协议（图像 + 音频切片）](#85-多模态感知分析与听觉审听协议图像--音频切片p2)
9. [工程性能与多规格交付（P2）](#9-工程性能与多规格交付p2)
10. [CLI 扩展总览与回归测试矩阵](#10-cli-扩展总览与回归测试矩阵)

---

## 1. 架构基线与设计红线

### 1.1 实施前基线

| Crate / 模块 | 现状能力 | 当前主要瓶颈 |
| --- | --- | --- |
| `crates/cli/src/source.rs` | `scan`、`resample`、`prepare`（Hermite 硬去削波、静态 DC、一阶次声高通、参考平衡） | 缺少亚满刻度去削波、脉冲/工频/相位修复、带宽截断检测与超分恢复；次声高通仅 6 dB/oct |
| `crates/dsp/src/decompose.rs` | 4096 点半重叠 WOLA 联合分解，严格加法重构（`< 1e-6`） | 固定长窗对打击乐瞬态有轻微涂抹；缺少频谱级 De-bleed |
| `crates/dsp/src/process.rs` | 2 阶 Biquad EQ、峰值硬拐点压缩/扩展、线性混合动态 EQ、减法去齿音、4x `tanh` 饱和、瞬态塑形 | 无软拐点/RMS/前瞻/侧链滤波/并行混合；动态 EQ 忽略 `ratio` 且有相移干湿混合问题；无 M/S、无线性相位、无多段动态/噪声门/共振抑制/空间效果 |
| `crates/engine/src/mix.rs` | 串行 `object → group → front → master` 与 `lfe` 路由，预留 `latency_samples: 0` | 未实现 Auto-PDC；无 Aux/Send 效果母线；LFE 分频采用 `x - low(x)` 减法补余；`mid_side_split` 输出 `[M, S, -S]` 易致相位相消 |
| `crates/qc/src/lib.rs` | 四路渲染器探测、1 ms 源峰值共享限幅、独立重放 QC、APAC/Cluster/AC-4 编解码回测 | 限幅仅看源采样峰值且固定 80 ms 释放；渲染超峰即弃用限幅并全局降静态增益；过峰报错缺少时间戳与对象归因；缺分频带相关性与 2.0/Mono 折算 QC |
| `crates/spec/src/scene.rs` | `Scene` / `Object` / `Effect` / `LowEnd` / `Master` 严格校验与规范哈希 | 仅支持标量 `Extent::Uniform`；自动化仅限增益和 512 帧线性位置斜坡 |

### 1.2 六条不可违背的工程红线

所有新增能力必须严格遵守既有系统约定，绝不以牺牲可信度换取功能堆叠：

1. **逐字节确定性与离线重放**：同一数值环境（`OS-ARCH` + 锁定库版本）下，给定冻结清单与 v2 配方，`mremix run` 必须逐字节重现完全相同的 ADM 与 PCM SHA-256。重放阶段不得调用渲染器、不得触发外部模型推理、不得引入未锁种子的随机源。
2. **v2 配方与旧场景哈希向后兼容**：`crates/spec/src/scene.rs` 与 `crates/qc/src/lib.rs` 中所有结构体扩展均须遵循 `Object::source_pan` 的既有模式——新增字段一律带 `#[serde(default, skip_serializing_if = "...")]`，缺省值精确对应旧版行为，保证历史 `scene.json`、`build.json` 和 `recipe.json` 序列化字节与哈希完全不变。若改动现有 DSP 算法内核（如 `dynamic-eq` 升级为 TPT SVF），必须通过显式模式字段区分新旧实现，严禁静默改变已有配方的码字。
3. **证据驱动与零静默修改**：任何源修复与超分步骤（去削波、去爆音、去工频、方位角对齐、DSEE/Apollo 超分）都必须在 `scan` 阶段产生机器可验证的 `confirmed` 证据，且在 `prepare` 中由调用方显式开启；不得在渲染、预览或编译阶段悄悄启用未声明的限幅、归一化或带宽扩展。
4. **加法守恒与时间零偏移**：分解重构误差保持 `< 1e-6`；所有预处理产物（含经过 `dsee-compat` / 线性相位滤波的 `clean_source.wav`）必须精确裁切对齐至原始帧数，`offset == 0`。
5. **独占原子输出**：所有新命令和临时桥接文件均通过 `mr_io::Outputs` 先暂存后独占原子发布，拒绝覆盖已有路径与逃逸符号链接。
6. **私有/第三方外部资产严格隔离**：`dsee-compat` 运行时对应的 Sony 固件资源、Apollo/pymss 模型权重、个人 HRTF 均留在仓库外，按大小与 SHA-256 锁定校验，缺失时优雅降级或明确以退出码 2 拒绝，绝不入库分发。

---

## 2. 分期路线图与模块依赖

```mermaid
flowchart LR
    subgraph P0["P0 · 核心痛点突破"]
        P0A["Render-Aware 真峰值共享限幅\n+ 前级软削峰"]
        P0B["QC 过峰时间戳\n与对象归因"]
        P0C["核心 DSP 升级\n(TPT SVF / 软拐点 / SC HPF / M-S)"]
        P0D["Auto-PDC 延迟补偿框架\n+ 线性相位 EQ"]
    end

    subgraph P1["P1 · 分轨处理、空间效果与跨端质检"]
        P1A["多段动态 / 共振抑制 / 滞回门 / 微延时 / 低频收窄 / 段落自动化"]
        P1B["空间拆分 / 去相关 / FDN 与卷积混响 / 节拍延迟 / 尾音保护"]
        P1C["LR4 与线性相位分频 / 低频对齐 / 相位旋转 / 限幅与谐波"]
        P1D["双阶段时间线 / 声场统计 / 三种折混 / 等响与差值试听"]
        P1E["次声高通 / 频谱侧链去串音"]
    end

    subgraph P2["P2 · 专业完备与效能"]
        P2E["DSEE 带宽恢复 / 截断证据 / 强制 postprocess"]
        P2A["Apollo 超分与单轨修复\n(复用 dsee-compat postprocess)"]
        P2B["经典源修复套件\n(AR 去削波 / De-click / De-hum / Azimuth)"]
        P2C["高层空间轨迹原语\n+ 三轴独立 Extent + 时间窗切轨"]
        P2D["频谱掩蔽 / 参考匹配 / 多模态图音诊断\n+ 多核确定性并行与多规格交付"]
    end

    P0D --> P1A
    P0D --> P1C
    P0B --> P0A
    P0C --> P1A
    P1A --> P1B
    P0D --> P1E
    P2E --> P2A
    P1D --> P2D
```

| 分期 | 目标定位 | 核心收益 |
| --- | --- | --- |
| **P0** | 打通响度、排障与基础 DSP 上限 | 解决 Atmos 响度上不去/超峰回退静态降增益、排障找不到超峰点、母线压缩生硬与缺少 M/S 处理的问题 |
| **P1** | 补齐混音、空间效果和低频管理，扩展跨端检查 | 独立处理分轨与湿声，对比混音和成品的动态，定位折混相消与过峰 |
| **P2** | DSEE 与 Apollo 超分、老录音修复、高级空间编排与多核加速 | 覆盖黑胶/磁带/重度有损老歌修复与单轨 AI 精修，同时在 Apple Silicon 多核上将制作与 QC 耗时缩减至 1/3～1/5 |

---

## 3. 母带限幅与响度引擎升级（P0）

### 3.1 现状问题定位

在 [`crates/qc/src/lib.rs`](../crates/qc/src/lib.rs#L151-L224) 中：
1. `probe()` 仅以 48 样本（1 ms）分块检测**未渲染源对象轨的最大样本峰值**，忽略了采样间真峰值（ISP）以及多对象在 7.1.4 / 双耳 HRTF 中叠加后的总线超峰；
2. 释放时间硬编码为 `3840` 样本（80 ms），面对密集底鼓/军鼓极易产生泵浦感；
3. 当实际写出的 ADM 经四路渲染后仍超出 `-1.0 dBTP` 时，第 222–223 行直接放弃限幅包络，回退为 `Gain::fixed(adjusted.min(base))`，导致单次短暂过峰拖低整曲静态增益。

### 3.2 Render-Aware 4x 真峰值共享限幅器

#### 核心思想
保持**全局共享同一增益包络**（确保空间声像比例、对象相对电平和 LFE/主路比例绝对不变），同时让 `compile` 的探测循环真正感知 **4 路渲染器 + 源轨** 的实际 4x 真峰值时间位置，把局部超峰收敛回共享包络而非全曲降增益；求解完成后，仍将纯数值化的 `Gain` 记录写入 `build.json` 与 `recipe.json`，确保 **`mremix run` 离线重放零渲染器依赖**。

#### 求解流程

```mermaid
flowchart TD
    A["1. 混合得到母带前浮点对象 + LFE"] --> B["2. 可选前级 4x 软削峰\n(仅作用于超阈值瞬态尖峰)"]
    B --> C["3. 初始探测：4x 真峰值估算源轨 + 试写 probe ADM 测四路渲染"]
    C --> D["4. 计算初始目标增益 target_db 与初始共享包络 G_0(t)"]
    D --> E["5. 写出候选 S24 ADM 并渲染四路"]
    E --> F{"所有路径峰值 <= ceiling?\n(硬线 <= -1.0 dBTP)"}
    F -->|是| G["通过：锁定最终 Gain 包络"]
    F -->|否| H["6. 提取四路渲染器中所有超峰时间窗\n按各路径已知/互相关群延时映射回源时间轴"]
    H --> I{"局部新增衰减后 max_gr <= max_reduction?"}
    I -->|是| J["7. 合并超峰块并平滑更新 G_k(t)\n(最多 4 轮迭代)"] --> E
    I -->|否| K["按超额量微调静态基底 db 并收敛包络"] --> E
```

#### 关键算法细节
1. **源侧 4x 过采样真峰值分块检测**：
   - 使用与 ITU-R BS.1770-4 一致的 4x 多相 FIR 滤波在 48 样本（1 ms）窗口内计算每轨真峰值，替代当前 `v.abs()` 样本峰值检测。
2. **渲染域过峰回溯（Render-to-Source Time Mapping）**：
   - 对每路渲染器输出运行 4x 真峰值扫描，找出所有 `tp(t) > ceiling` 的 1 ms 窗；
   - 四个渲染后端都用双脉冲逐声道校准。双耳源窗额外向前取 2 ms、向后取 1 ms。创作延尾仍在交付帧内，无法归因的渲染器尾声保留为 `unresolved`。
   - 将四路 + ADM 源轨的同位置衰减需求逐块取 `max`，合并进 `Gain::blocks` 并受 `max_reduction` 上限约束。
3. **双级自适应释放（Dual-Stage Adaptive Release）**：
   - 将当前固定 80 ms 指数衰减升级为两级包络取最小值：
     - **快释通道（Transient）**：`fast_release_ms`（默认 25 ms），快速消化孤立的鼓头/拨弦短尖峰，减少拖尾；
     - **慢释通道（Program）**：`--release-ms`（默认 160 ms），在连续高密度过载区间缓慢托底，消除低频互调失真与抽吸感；
   - 保持 `attack = lookahead_ms` 的余弦平滑前瞻斜坡，零过冲。
4. **前级透明软削峰器（Master Soft Clipper，可选）**：
   - 位置：在 `Gain` 静态增益与共享限幅器之前（仅当 `master limit --soft-clip-db` 显式启用时生效）；
   - 算法：4x 过采样（复用 [`process.rs`](../crates/dsp/src/process.rs#L111-L138) 的 65-tap 线性相位 Blackman-Sinc 结构），分段平滑软削峰函数（阈值以下完全线性 1:1 透传，避免低电平染音；阈值以上平滑渐近至上限，仅削平 1–2 ms 的极短尖峰），默认关闭，可选 `clip_threshold_db` 与 `clip_knee_db`。

### 3.3 数据结构与向后兼容

在 `crates/spec/src/scene.rs` 的 `Master` 与 `crates/qc/src/lib.rs` 的 `Gain` 中仅追加带默认跳过序列化的可选字段：

```rust
// crates/spec/src/scene.rs -> Master 新增字段
#[serde(default, skip_serializing_if = "Option::is_none")]
pub limiter_mode: Option<String>, // None => 旧版 "source_peak", 可选 "render_aware_tp"
#[serde(default, skip_serializing_if = "Option::is_none")]
pub release_ms: Option<f64>,      // 慢释时间，默认 80.0 (旧版) / 160.0 (新版)
#[serde(default, skip_serializing_if = "Option::is_none")]
pub fast_release_ms: Option<f64>, // 快释时间，默认 25.0
#[serde(default, skip_serializing_if = "Option::is_none")]
pub soft_clip_db: Option<f64>,    // 软削峰最大削峰余量，None = 关闭

// crates/qc/src/lib.rs -> Gain 新增字段
#[serde(default, skip_serializing_if = "Option::is_none")]
pub mode: Option<String>,
#[serde(default, skip_serializing_if = "Option::is_none")]
pub fast_release: Option<usize>,
#[serde(default, skip_serializing_if = "Option::is_none")]
pub soft_clip_threshold: Option<f64>,
```

> 当上述字段均为 `None` 时，`Gain::envelope()` 与 `Master` 序列化结果与 v0.1.0 逐字节一致。

---

## 4. 核心混音 DSP 升级与 Auto-PDC（P0 / P1）

### 4.1 自动延迟补偿框架（Auto-PDC）与缓存隔离（P0）

P0 在 [DSP 处理入口](../crates/dsp/src/process.rs) 按节点补偿算法延迟。P1 延续这个约定，保留用户设置的微延时和空间效果时值。

1. **处理器延迟声明接口**：每个 DSP 节点提供 `latency_samples(fx: &Effect) -> usize`（最小相位 IIR 为 `0`；线性相位 FIR 为 `(taps - 1) / 2`；带前瞻动态器为 `(lookahead_ms * 48.0).round()`）。
2. **局部零偏移补偿（离线场景最优方案）**：
   - 由于 `mremix` 为全曲离线处理，单个有延迟 `L` 样本的 DSP 节点在内部执行时，可前后零填充（或边界镜像延拓）并**在节点输出端直接左移裁去 `L` 样本**，将有效延迟归零；
   - 相比传统实时 DAW 需给所有兄弟轨道加延迟缓冲，离线局部延迟补偿既**避免整曲尾帧漂移**，又保证并行支路（对象、分组、`front`、LFE、侧链）始终严丝合缝对齐在同一采样时钟上；
   - 日志字段 `latency_samples` 继续忠实记录节点内部引入并已补偿的原始群延时，供诊断审计。
3. **DSP 缓存**　按算法和处理记录区分 `dsp-v1`、`dsp-v2`、`dsp-v3`。参数曲线进入节点身份。移动或删除节点时曲线随节点移动或删除。

### 4.2 现有 DSP 处理器升级（P0）

| 处理器 | 现状短板（[`process.rs`](../crates/dsp/src/process.rs)） | 升级规格 |
| --- | --- | --- |
| **`eq`** | 仅 6 种 2 阶 IIR；无 M/S；无高阶斜率；无线性相位 | 新增 `notch`、`allpass`、`tilt`；支持 `slope_db`（12/24/48 dB/oct 级联 Butterworth/LR）；支持 `channel_mode`: `stereo`（默认）/ `mid` / `side` / `left` / `right`；支持 `phase_mode`: `minimum`（默认）/ `linear`（Kaiser 窗 FIR，Auto-PDC 补偿） |
| **`dynamic-eq`** | 固定滤波器干湿线性混合，忽略 `ratio`，大增益有相位畸变 | 新增 `engine: "svf"`（Cytomic TPT State-Variable Filter），逐采样平滑调制增益系数，支持完整 `threshold` / `ratio` / `max_range_db` 与向上/向下动态，并支持 `channel_mode`（如仅动态压制 Side 齿音或 Mid 鼻音） |
| **`compressor` / `expander`** | 纯峰值硬拐点；无前瞻；无侧链高通；无干湿比；无自动释放 | 新增可选字段：`detector`（`peak` / `rms`）、`knee_db`（0–24 dB 软拐点）、`lookahead_ms`（0–10 ms）、`sc_highpass_hz`（20–500 Hz 侧链高通，防止低频触发总线抽吸）、`sc_lowpass_hz`、`mix`（0–1 并行混合）、`auto_release`（双时间常数） |
| **`deesser`** | 仅 bandpass 减法，高衰减边缘有相移残留 | 新增 `mode`: `split_band`（默认）/ `wideband_shelf`（高频搁架动态衰减）以及 `delta_audition`（供试听被切成分） |
| **`saturation`** | 仅全频对称 `tanh`（纯奇次谐波），无干湿比与频带限制 | 新增 `topology`: `tanh`（默认）/ `tube`（非对称偶次谐波 + DC 阻断）/ `tape`（带高频软滚降）/ `soft_clip`；新增 `band_low_hz` / `band_high_hz` 频带隔离与 `mix`（干湿混合）+ 等响补偿选项 |
| **侧链来源** | [`mix.rs`](../crates/engine/src/mix.rs#L91-L95) 仅能读取冻结清单的原始未处理 stem | 支持 `sidechain_tap`: `raw`（默认，兼容旧配方）/ `post_dsp`（读取目标对象或分组经过分解、DSP 与增益自动化后的信号；通过拓扑排序防循环依赖） |

### 4.3 新增核心混音 DSP 处理器（P1）

1. **`multiband`（多段动态处理器）**
   - 采用 4 阶 Linkwitz-Riley 相位相干分频（或可选线性相位 FIR 分频），支持 2–4 个频段（默认分频点 `120 Hz / 1.5 kHz / 8 kHz`），每段独立配置压缩/扩展参数与干湿比，适用于 `front` 残差、编组总线和 `master` 母带。
2. **`resonance`（离线动态共振抑制器，类 Soothe2）**
   - 在 4096 点 75% 重叠 STFT 域内，对每帧局部对数功率谱计算宽平滑包络（背景基底）与窄峰值突出度（Prominence），仅对超过设定阈值 `sharpness` / `threshold` 的尖锐共振峰施加平滑时间-频率增益衰减（限制在 `max_cut_db` 与指定频段 `[min_hz, max_hz]` 内），支持 M/S 模式与 Delta 试听。
   - 专门解决 AI 分轨人声金属毛刺、失真吉他 2–4 kHz 刺耳峰与镲片共振。
3. **`gate`（滞回智能噪声门）**
   - 独立于 `expander`，提供 `open_threshold_db`、`close_threshold_db`（滞回防止临界抖动）、`hold_ms`、`lookahead_ms`、`range_db`（最大衰减下限，避免死静音不自然）与侧链带通滤波。用于清理鼓轨串音与分轨静音段泄漏。
4. **`align`（对象级微延时、极性与全通相位旋转）**
   - 支持样本级整数延时与 Sinc 分数亚采样延时（±50 ms，精度 0.01 sample）、`polarity: invert`、以及指定中心频率和 Q 值的全通相位旋转器，统一解决鼓组多轨、叠录吉他和外部分轨的相位对准问题。
5. **`bass-mono`（低频单声道收敛 / Elliptical Filter）**
   - 在指定截止频率（如 90–150 Hz）以下用 LR4 / 线性相位高通滤出 Side 通道（或按比例衰减 Side），保持 Mid 完整不动，彻底消除立体声低频在空间渲染与单声道折算时的相位塌陷。
6. **创意空间效果母线（Aux Send：空间混响与 3D 节拍延迟）**
   - **架构边界**：依然严格遵守“不烘焙监听房间混响、7.1.2 全频床默认静音”的工程约定；创意混响与 3D 延迟作为独立的 **Aux Bus**，其湿声输出路由为**固定坐标或动态坐标的独立对象群**（例如 4 点环绕+4 点天空对象，计入 118 对象预算），拥有独立电平、自动化和静音/独听控制。
   - **`reverb`**：内置确定性多通道 FDN（Feedback Delay Network，全质数延迟线 + 阻尼滤波 + 前期预延迟 `pre_delay_ms` + 扩散控制）以及可选多通道卷积混响（输入用户指定并按 SHA-256 锁定的 IR 文件），特别适合给 `dry_wet` 去混响后的干人声/干军鼓重新塑造与 3D 声场匹配的空气与纵深。
   - **`aux delay`**：支持毫秒或直接读取 `structure.json` 拍点网格（如 `1/8`、`1/4D`、`1/2` 拍）的确定性多抽头延迟，每个抽头（Tap）可指定独立衰减、高低通滤波与目标 `XYZ` 坐标。
7. **段落级 DSP 参数自动化（P1 后期）**
   - 扩展 `automation` 支持按 `--section` / `--bar` 对指定 DSP 节点索引的参数（如 `gain_db`、`frequency`、`mix`、`bypass`）做余弦平滑插值，实现主歌与副歌的动态音色/空间层次过渡。

**P1 的发送和自动化规则**

- 整轨、编组、拆分子对象和直达声、环境声均可发送到 Aux。默认推子后，推子前保留对象 DSP。关闭发送允许尾音自然衰减。独听默认干声，`--with-effects` 加入本轨湿声。临时静音关闭本轨全部发送，保留侧链触发。
- 卷积 IR 按内容摘要和声道顺序绑定。归档只收录实际引用的文件，按 SHA-256 去重。移走原文件后可以从解包目录重放。
- DSP 参数默认保持至下一个控制点，`--section-only` 在段末恢复。线性相位 EQ 只允许平滑旁路，频率和增益固定。

---

## 5. 独立 LFE 与低频管理增强（P1）

1. **真互补交叉分频（True LR4 / Linear-Phase Crossover）**
   - **现状**：[`mix.rs`](../crates/engine/src/mix.rs#L377-L411) 的主路高通采用 `x - low(x, hz)` 补余减法。当低频送往 LFE 并再经 22 Hz HPF + 80 Hz LR4 LPF 后，LFE 与主路在分频点附近幅频与相位不再互补。
   - **增强**：为 `Send` 增加 `crossover_mode`: `subtractive`（默认，兼容旧配方）/ `lr4_complementary`（主路走同频点 LR4 高通，并对主路与 LFE 统一补偿 LFE 支路的 80 Hz 滤波器相位）/ `linear_phase`（对称 FIR 互补高低通 + Auto-PDC）。
   - 在分频节点验证 LR4 的相位和幅频，或 FIR 的对齐与重构。发送分频点高于母线低通时保留设置，报告额外衰减。母线再经单声道合并、滤波、增益、相位与静音处理，最终成品需单独复测。
2. **升级 `lfe align` 算法与全通相位旋转**
   - **现状**：[`listen.rs`](../crates/cli/src/listen.rs#L125-L141) 仅截取前 2 秒未滤波的 `front` 总和与 LFE 做宽带互相关，易被中高频乐器干扰。
   - **增强**：
     - 先将前方代理信号带通至 `30–100 Hz`；
     - 在全曲中自动挑选低频能量前 30% 的活跃窗口做能量加权互相关与相干群延时估计（同时报告多段落一致性，避免仅看开头误判）；
     - 在 `LowEnd` 中增加可选 `allpass_hz` / `allpass_q` 相位旋转器，当纯整数延时无法同时对齐 40 Hz 与 80 Hz 时，通过全通滤波旋转交叉带相位，消除 `check_lfe_phase` 告警。
3. **LFE 独立峰值限制与心理声学低音增强**
   - 允许在 `lfe` 母线上开启专用低失真透明限幅器（带次声保护），避免极端低频瞬态在全局峰值约束下压垮全曲对象的响度余量；
   - 在 `lfe synth` 中补充 `subharmonic_pll`（带门限包络跟踪的锁相半频合成，消除过零翻转的高频抖动）；同时在主路 DSP 中增加 `harmonic_bass`（为底鼓/贝斯主路生成可控 2/3 次低频谐波，让双耳耳机与中小音箱也能感知丰满下潜）。

---

## 6. 音频修复、源预处理与音频超分辨率（P1 / P2）

**分期界限**　P1 交付第 6.4 节的次声高通和频谱去串音。下述新增缺陷检测、DSEE 运行时、带宽判据、强制后处理和 Apollo 集成均在 P2。P1 构建、试听、QC 和重放无需 DSEE。

### 6.1 `scan` 缺陷与带宽截断证据扩展（P2）

扩展 [`crates/analysis/src/lib.rs`](../crates/analysis/src/lib.rs#L168-L206) 与 [`crates/cli/src/source.rs`](../crates/cli/src/source.rs#L75-L119) 的 `evidence` 结构，全部坚持“机器实测证据先确认，再允许 `prepare` 执行”：

| 证据 ID | 检测方法 | 触发 `confirmed: true` 的判定条件 | 输出关键诊断字段 |
| --- | --- | --- | --- |
| `bandwidth_limited` | 复用 16384 点 Welch 功率谱（500 Hz 带宽滑窗），在 10–21 kHz 扫描陡崖式低通跌落 + 结合 `bandwidth_999_hz` 与 `provenance` 源编码信息 | 在 `cutoff_hz ∈ [10000, 20500]` 处相邻 1 kHz 跌落 > 24 dB 且上方均落入基底（`< -75 dBFS`），或 `provenance` 确认系有损编码且 `bandwidth_999_hz < 19500` | `cutoff_hz`, `cliff_db`, `upper_floor_db`, `suggested_profile` (`mp3128` / `aac128` / `apollo`), `suggested_postprocess_bands` |
| `declip`（增强） | 除满刻度平顶外，增加亚满刻度平顶（任意局部峰值 ≥ -3 dBFS、连续 ≥ 3 样本方差极小且两侧斜率突变）检测 | 检出至少 1 处确认削波区间 | `intervals`, `clip_type` (`hard_fullscale` / `sub_fullscale_limiter`), `max_run_samples` |
| `declick` | 4 阶高通残差 + 滑窗 MAD（中位绝对偏差）检测孤立 1–16 样本脉冲尖峰 | 异常脉冲超过阈值（如 > 12×MAD）且局部非鼓瞬态特征 | `events: [[ch, start, end], ...]`, `count` |
| `dehum` | 65536 点高分辨率 FFT 扫描 50 Hz 或 60 Hz 基频及其 2–6 次谐波极窄带线谱 | 基频及至少 2 个谐波在 ±0.5 Hz 内突出局部底噪 > 12 dB 且全曲持续稳定 | `fundamental_hz` (50/60), `harmonics`, `snr_db` |
| `azimuth` | 4–14 kHz 频段全曲分窗 GCC-PHAT 广义互相关，检测恒定 L/R 微时延与单侧极性反转 | 全曲 > 80% 活跃窗测得一致非零时延（`abs(lag) >= 0.15 sample` 且方差极小），或低中频持续反相（`corr < -0.7`） | `lag_samples`, `polarity_inverted`, `coherence` |

### 6.2 `dsee-compat` 集成规格（强制 `postprocess` 与自动接缝）（P2）

基于关联工程 `dsee-compat` 的实测机制（`docs/DSEE.md`）与原生后处理库（`docs/POSTPROCESS.md`），将其作为 **`prepare` 阶段的可选、证据驱动、隔离式 48 kHz 有损带内带宽恢复引擎**。

#### 6.2.1 适用边界与模式约束

1. **只针对 48 kHz 有损带内恢复**：
   - 根据 `dsee-compat` 实测分支表（`docs/DSEE.md` 第 4 节），在 48 kHz 输出下：
     - `source-profile = pcm` 仅运行 DRX（±0.5 LSB 量化残差），**不开启 DSX 高频补偿**；
     - **`source-profile = aac128` 或 `mp3128`** 才会启用 DRX + DSX 带内补偿，且无需升采样到 96 kHz，天然贴合 `MacinRemix` 的 48 kHz ADM 工作流。
   - **禁止假标无损源**：若 `scan` 未检出 `bandwidth_limited.confirmed == true`，`prepare --dsee` 默认拒绝执行（防止把原生完整 20–24 kHz 母带假标成 `aac128` 破坏高频质感）。
   - 若用户明确需要 96 kHz 仅做极端 20–24 kHz 过渡柔化或 Hi-Res 副产品母版，可显式传 `--dsee-rate 96000`（经 `postprocess` 后由 `soxr VHQ` 降采样回 48 kHz，默认保持 `48000`）。

2. **强制开启 `postprocess`（不可绕过）**：
   - 在 `MacinRemix` 管线中调用 `dsee-compat` 时，**强制联合运行 `dsee-compat postprocess`**，原因有三：
     1. 消除 DSX 在原信号滚降边缘产生的频谱台阶（接缝）；
     2. **彻底避免 16-bit 降级**：`dsee-compat process` 只收 PCM16，而 `postprocess` 以原始高比特 PCM32 作为 `--reference`，保证 `crossover-low` 以下 **100% 保留原始高比特深度 PCM**；
     3. 获取精确的 `effective_reference_delay` 以裁切前置延迟和排空尾帧，保障 `offset == 0`。

#### 6.2.2 端到端数据流（双轨防降级 + 自动接缝 + 零偏移裁切）

```mermaid
flowchart TD
    S["工作源 48 kHz 立体声 f32\n(长度 N 帧，已可选完成 declip/dc/hpf)"] --> G["1. 计算安全预衰减 pre_gain_db\n使峰值 <= -3.0 dBFS (防 PCM16 内部削波)"]
    G --> P16["2. 确定性 TPDF 抖动量化\n写出临时 48 kHz PCM16 RIFF WAV"]
    G --> P32["3. 无损缩放写出临时 48 kHz PCM32 RIFF WAV\n(保留完整 24-bit+ 动态精度作为 reference)"]
    P16 --> DSEE["4. 子进程调用 dsee-compat process\n--assets MREMIX_DSEE_ASSETS\n--output-rate 48000 --source-profile mp3128|aac128\n--postprocess none"]
    DSEE --> RAW["临时 dsee_raw.wav (PCM32, 长度 N + delay + tail)"]
    RAW --> PP["5. 子进程调用 dsee-compat postprocess\n--reference ref_pcm32.wav --input dsee_raw.wav\n--mode combined --mix auto --auto-mix-objective seam\n--crossover-low/high & --fit-low/high & --envelope-low/high\n(由 scan 的 cutoff_hz 自动推导)"]
    P32 --> PP
    PP --> OUT["临时 dsee_post.wav (PCM32) + JSON 诊断"]
    OUT --> ALIGN["6. 读取 effective_reference_delay = D\n精确裁切区间 [D, D + N)，还原 -pre_gain_db 增益"]
    ALIGN --> CHECK["7. 强制验真：\n• 输出帧数 == N 且全有限无削波\n• 200 Hz–8 kHz 与原源滞后 0 样本相关性 > 0.9999\n• 若 auto_mix.fallback==true 或 effective_mix==0 则记录告警"]
    CHECK --> CLEAN["产出冻结工作源 clean_source.wav + prepared.json"]
```

#### 6.2.3 按 `cutoff_hz` 自动推导 `postprocess` 三组频点（关键避坑）

由于 `dsee-compat postprocess` 的默认频点（`crossover 18000–22000`、`fit 15000–19500`、`envelope 18500–22000`）是面向 44.1/48 kHz 升 96 kHz 设定的，且 `--mix auto` **不会自动移动 `crossover` 或 `adaptive` 的 `fit/envelope` 区间**，在 48 kHz 下处理 15–18 kHz 截断的 MP3/AAC 时必须由 `mremix` 根据 `scan` 测出的 `cutoff_hz` 自动映射：

设 `c = cutoff_hz`（要求 `c >= 13000 Hz`；若 `c < 13000 Hz`，说明低通截断低于 `dsee-compat --mix auto` 要求的 `crossover_low >= 12000 Hz` 边界，应提示改用 Apollo 方案）：

| 参数 | 自动推导公式（48 kHz 输出，Nyquist = 24000 Hz） | 示例：`c = 16000 Hz`（典型 128k MP3） | 示例：`c = 18500 Hz`（高码率 AAC） |
| --- | --- | --- | --- |
| `--crossover-low` | `clamp(c - 1500, 12000, 19500)` | `14500 Hz` | `17000 Hz` |
| `--crossover-high` | `clamp(c + 1500, crossover_low + 2000, 22000)` | `17500 Hz` | `20000 Hz` |
| `--fit-high` | `crossover_low - 500` | `14000 Hz` | `16500 Hz` |
| `--fit-low` | `max(fit_high - 3500, 8000)`（保证跨度 ≥ 1500 Hz） | `10500 Hz` | `13000 Hz` |
| `--envelope-low` | `crossover_low + 500` | `15000 Hz` | `17500 Hz` |
| `--envelope-high` | `min(crossover_high + 1000, 22500)` | `18500 Hz` | `21000 Hz` |
| `--mode` / `--mix` | `combined` / `auto`（默认 `seam` 目标，`--curve cosine`） | 同左 | 同左 |

> 所有参数均保留 CLI 覆盖开关（`--dsee-mode mix|combined`、`--dsee-mix <0..1|auto>`、`--dsee-crossover-low/high`），默认全自动且保证所有端点严格低于 `24000 Hz`、`seam` 评估窗稳落于 `23000 Hz` 以内、`adaptive` 拟合区完全避开截断黑洞。

#### 6.2.4 桥接层、隔离与审计规范

- **外部工具发现**：在 `crates/io/src/lib.rs` 中新增 `dsee-compat` 查找（环境变量 `MREMIX_DSEE_COMPAT`、同目录、`PATH`），资源根目录由 `MREMIX_DSEE_ASSETS` 或 `--dsee-assets` 提供；`mremix doctor --json` 报告 `dsee_compat` 可用性及 `inspect` 校验结果。
- **临时 RIFF PCM 桥接**：在 `mr_io::Audio` 中新增 `write_pcm16_dithered(path, seed)` 与 `write_pcm32(path)`，仅写出标准 RIFF/WAVE format tag 1（不写 RF64/extensible），单次调用通过独立子进程规避 `DSEE_BUSY`，临时文件随 `TempDir` 自动清理。
- **审计写入 `prepared.json`**：完整记录：
  - `dsee_compat_sha256`、`assets_inspect`（固件版本与资源校验状态）、`source_profile`、`output_rate`、`pre_gain_db`、`dither_seed`；
  - `postprocess` 返回的完整 JSON（`effective_mix`、`reference_delay`、`alignment_correlation`、`auto_mix` 中的 `seam_score_before/after`、`phase_limit`、`fallback`/`reason`）；
  - 裁切对齐后的低中频相关性校验值与 `before/after` 1/3 倍频程频谱对比。
- **确定性说明**：DSEE 与后处理发生在冻结工作源之前；冻结后的 `clean_source.wav` 由 SHA-256 锁定，后续全部混音、母带和 v2 配方重放完全脱离 `dsee-compat` 依赖。

---

### 6.3 Apollo 与 AI 超分 / 分轨修复（复用 `dsee-compat postprocess`）（P2）

`dsee-compat` 与 AI 音频超分辨率是**互补关系**：

| 场景 | 推荐引擎 | 理由 |
| --- | --- | --- |
| 轻中度有损整曲（MP3/AAC ≥128k，截断 ≥13 kHz） | **`dsee-compat` + `postprocess`** | 极快、低幻觉、立体声相位极稳、接缝可量化控制 |
| 重度编码伪影（水声/预回声）或极低截止（<13 kHz 老录音） | **Apollo Universal**（`pymss` MLX）+ `dsee-compat postprocess` | Band-Sequence 复数频谱重建可修补中高频编码振铃并重建低截止高频 |
| **AI 分轨后单轨精修**（干人声/吉他/镲片分离后发暗或带水声） | **Apollo Vocals**（`pymss` MLX）或纯 DSP 谐波扩展 | DSEE 按整曲分布设计，单轨人声用专门的 `apollo_vocals` 效果显著更自然 |

#### 工程接入设计
1. **`pymss` 恢复类模型支持**：
   - 在 `tools/mremix-triage/candidates.lock.json` 中新增 `restoration` 模型组（如 `apollo_uni`、`apollo_vocals`、`apollo_mp3`），标记 `"task": "restore"` 与 `"model_type": "apollo"`；
   - 在 [`models.py`](../tools/mremix-triage/models.py#L67-L101) 与 [`backend.py`](../tools/mremix-triage/backend.py#L229-L288) 中为 `task == "restore"` 分支放开“单输出不计算互补差分”的规则，仍严格要求 MLX FP32、全有限输出、全静音零输出与 48 kHz 往返帧数零误差的 `--smoke` 检验。
2. **跨模型复用 `dsee-compat postprocess`**：
   - `dsee-compat postprocess` 完全不加载 Sony 资源，任何 AI 超分模型（Apollo，或后续扩展的原生 48 kHz FLowHigh / FlashSR）的输出都可经同一套 PCM32 桥接喂给 `dsee-compat postprocess --mode combined --mix auto`，统一获得**低频 100% 保真 + 接缝平滑 + 3 dB 相位抵消护栏**；
   - 若未来接入单声道 Vocoder 类 48 kHz 模型（FLowHigh / FlashSR），除复用 `postprocess` 外，额外加一道 **12–24 kHz 高频 L/R 相位相关性检查**（防止高频立体声散焦）。
3. **两条落地入口**：
   - **工作源入口**（待实现）　`mremix prepare --restore apollo_uni`（受 `bandwidth_limited` 证据或显式声明控制，结果冻结为 `clean_source.wav`）；
   - **单轨入口**（[已实现](CLI.md#apollo-单轨修复)）　`mremix stems restore <stem.wav> --model apollo_vocals --postprocess auto -o restored.wav`——产出独立修复后的分轨，按外部具名轨进入 `stems freeze` 或作为对象后处理输入，不破坏原始混音的加法残差结构。
   - **与分解带宽的衔接**：[`decompose.rs`](../crates/dsp/src/decompose.rs#L174) 当前在 19–20 kHz 用余弦滚降将极高频留给 `front`。对经 48 kHz 谐波扩展或超分精修后的独立对象，在分解后对象 DSP 链上施加可控 `exciter`（纯 Rust 谐波带宽扩展），即可让移动对象本身也具备 20 kHz 以上的自然空气感。

---

### 6.4 经典源修复与分轨去串音工具套件（P1 / P2）

1. **AR 去削波升级（P2，已实现）**：保留现有三次 Hermite 作为 `declip_method: "hermite"` 默认（兼容旧 `prepare_spec`），新增 `declip_method: "ar"`（Burg/Levinson-Durbin 自回归双向插值，阶数 16–32，带过冲安全检查），同时支持亚满刻度限幅平顶修复；并支持 `prepare --resample` 对非 48 kHz 削波源先在原采样率完成去削波/去直流后再经 `soxr VHQ` 浮点升频至 48 kHz，避免重采样 Sinc 振铃抹平削波平顶。实际使用 16 阶 Burg，详见[证据与回退规则](CLI.md#亚满刻度检测与去削波)。
2. **升级次声高通（P1）**：[`source.rs`](../crates/cli/src/source.rs#L234) 默认保持兼容，新增 `--highpass-order 1|2|4|linear`（建议日常工作流使用 4 阶 Butterworth 或线性相位 FIR，消除 6 dB/oct 对 40–60 Hz 基频的连带衰减）。
3. **De-click / De-hum / Azimuth 修复（P2）**：
   - `prepare --declick`：基于 `evidence.declick` 检出的脉冲区间做双向 AR 插值重建；
   - `prepare --dehum`：基于 `evidence.dehum` 的基频与谐波表施加高 Q（Q=30–60）级联陷波或锁相正弦抵消；
   - `prepare --fix-azimuth`：基于 `evidence.azimuth` 做 Sinc 分数延迟对齐或单侧极性校正，直接提升后续 `directional_mono` / `directional_split` 的声像提取率。
4. **频谱级侧链去串音（Spectral De-bleed，P1）**：
   - 新增 `dsp debleed --object A --sidechain B --strength 0.6 --floor-db -24`，在 STFT 域按侧链功率占比平滑衰减目标轨的串音时频点；
   - `--return-to-front` 把该节点输入与输出的差值加到 `front`。验收节点处的逐样本相加误差。下游动态、声像和空间渲染会改变总功率。
5. **双分辨率 STFT 分解（P2，已实现）**
   - [`multichannel_wiener_transient`](CLI.md#hpss-双分辨率联合分解) 对各先验轨与未分配残差做立体声联动 HPSS。瞬态支路使用 1024 点短窗，谐波支路使用 4096 点长窗，分别联合 Wiener 求解，以减少起音前的泄漏。两路叠加后检查重构误差 `< 1e-6`。

---

## 7. 空间音频编排扩展（P1 / P2）

1. **三轴独立对象尺寸（Anisotropic Extent，P2）**
   - [`adm.rs`](../crates/engine/src/adm.rs#L53) 底层 `macin_atmos::Extent` 已支持三维 `[x, y, z]`，但 `Scene` 目前仅开放标量 `size`。
   - 在 `Object` / `Component` / `Move` 中增加可选字段 `extent_xyz: Option<[f64; 3]>`（缺省回退 `[size; 3]`，完全兼容旧配方），支持诸如“铺底弦乐横向宽 `0.6`、纵深薄 `0.15`、高度薄 `0.1`”的精细雕塑。
2. **高层空间轨迹生成器（Trajectory Primitives，P2）**
   - 新增 CLI 命令 `mremix object trajectory`：
     - `arc`：起点到终点沿外球壳自动绕避中心禁区 `[-0.6, 0.6]` 的平滑圆弧；
     - `orbit`：绕听众水平或倾斜平面的匀速/节拍同步环绕；
     - `pendulum`：绑定 `structure.json` 的 `--bars` / `--beats` 做左右或前后周期摆动；
     - `elevate`：在指定段落内平滑抬升/降落 Z 轴高度。
   - **关键约束**：命令执行时直接采样展开为符合 512 帧网格、`clear()` 禁区校验与最大步长限制的标准 `Vec<Move>` 写入 `scene.json`——引擎、ADM 写入与 v2 重放无需任何新增格式。
3. **直达声 / 漫反射拆分与相位去相关器（P1）**
   - 新增拓扑 `direct_ambience`：在 STFT 域基于双声道相干度将立体声分轨拆为“高相干直达声”与“低相干立体声环境声”，直达声精准定位，环境声可独立送往环绕/天空对象，避免直接移动全混响轨导致声像发糊；
   - `dsp decorrelate` 对实际输出分支施加确定性全通网络，适用于单声道拓宽、立体声、正负 Side 或环境声。用折混质检复查相位与低频损失。
4. **首尾微淡入淡出与尾音保护（Tail Padding，P1）**
   - 在 `Scene` 中增加可选 `tail_padding_samples`（缺省 `0`）：当工程引入混响、延迟或长衰减高通滤波时，可显式延长尾音帧数并施加以 5–50 ms 余弦微淡出，防止曲尾余音被硬截断爆音；同时支持曲首 1–5 ms 防点击微淡入。
   - `scene tail` 保持冻结源、分解与残差帧数不变。延长仅进入混音、LFE、预览、母带、ADM、QC 和对应重放阶段。
5. **局部时间窗切轨与双耳声源解耦辅助（P2）**
   - 面向原曲局部停顿或稀疏段落里的孤立空间彩蛋/特效（例如单次打击声、瞬间环绕音效）：新增原生工具 `mremix stems slice <stem.wav> --start S --end E [--fade-ms 15] [--channel stereo|left|right|mono] -o sliced_dir/`，原子产出目标时间窗切片轨与主轨互补扣除轨，并验证逐样本相加守恒（`< 1e-6`），便于按具名外部轨直接进入 `stems freeze`。
   - 当源音效本身已烘焙双耳 ITD（如 `0.3–0.7 ms`）或反相矩阵编码时，支持仅抽取近耳单声道（`--channel left|right`）或先对齐微时差/极性再并单声道，直接放置到真实三维点声源坐标（如侧后方 `Y < 0`、`size = 0`），彻底避免送入 `front` 触发“双耳叠双耳”或实体音箱前后反转。

---

## 8. 分析、测量、试听与 QC 诊断工具（P0 / P1 / P2）

### 8.1 QC 过峰事件定位与对象归因（P0）

在构建与独立 QC 中使用 `--peak-hotspots` 定位过峰时刻和活跃对象。

**设计规格**：
- 在 `crates/analysis/src/peaks.rs` 中新增 `peak_hotspots(a: &Audio, threshold_dbtp: f64, top_n: usize)`：使用 4x 真峰值扫描返回前 `N` 个超标事件（按间隔 ≥ 50 ms 去重），每个事件包含：
  - `sample`、`seconds`、所在 `section` / `bar` / `beat`（若存在 `structure.json`）；
  - `channel`、`true_peak_dbtp`、`excess_db`；
- 在过峰时刻前后各 5 ms 按母带前对象轨与 LFE 的 RMS 排序，并列出峰值。排名用于排查，不能据此推断渲染贡献百分比。

### 8.2 分频带相位相关性与 Downmix 兼容性 QC（P1）

1. **5 段分频带相位相关性**：
   - 在 `analysis::characterize()` 中，除全频 `lr_correlation` 外，新增 `band_correlation`：`sub (20–80 Hz)`、`low (80–250 Hz)`、`low_mid (250–1000 Hz)`、`mid (1–6 kHz)`、`high (6–20 kHz)`。
   - 在 `qc` 中，若双耳或立体声下混在 `sub` / `low` 频段相关性 `< 0.2`，自动发出 `low_end_phase_warning`。
2. **5.1 / 2.0 Stereo Downmix 与 Mono Fold-Down 兼容性检查**：
   - 从 `triple-balance` 的 7.1.4 输出派生 5.1、Lo/Ro 与 Mono。矩阵版本 `mremix-714-v1` 和系数写入报告。三种折混超峰都只告警，保留四路必测渲染和 ADM 的原有硬上限。
   - 测量并报告：
     - 2.0 与 7.1.4 的响度差（`downmix_lufs_delta`）与真峰值；
     - 按 1/3 倍频程将 Mono 功率与左右平均功率比较。有效频带衰减超过 3 dB 时发出 `mono_fold_cancellation`。

### 8.3 等响 A/B 试听与 Delta 差值试听（P1）

- `preview` 和 `render` 的 `--match-lufs -18` 对试听 WAV 施加统一增益，报告 `audition_gain_db` 及前后实测结果。超过 0 dBTP 仍保留指定响度并告警。场景和正式 ADM 不变。
- **`mremix compare A.wav B.wav --match-lufs --export-delta delta.wav`**：输出响度对齐后的 A、B 副本以及相位反转差值轨 `B_matched - A_matched`，方便直接听清某条 EQ、压缩、De-esser或去混响究竟改变了什么成分。

### 8.4 高级混音与母带诊断工具（P1 / P2）

1. **时间序列动态与段落总览（P1）（`mremix analyze --timeline`）**：
   - 输出 400 ms `momentary_lufs`、3 s `short_term_lufs`、`psr`（`Peak - Short-Term LUFS` 实时动态余量）、`crest_factor_db` 的极值与分位数；
   - `analyze scene.json --timeline` 测量主母线 DSP 之后、最终母带增益和限幅之前的 7.1.4 混音。`qc --timeline` 复用成品渲染。两者按同一曲式比较响度、DR、真峰值和频带比例。
2. **频谱掩蔽与人声清晰度分析（P2）（`mremix analyze scene.json --masking vocals,guitar`）**：
   - 在 1/3 倍频程 / ERB 临界频带内计算两条活跃轨道的时间-频率重叠能量，报告冲突最严重的段落与频段（例如 `chorus_1: 315–500 Hz overlap 0.78`）；
   - 自动统计人声核心可懂频段（1–4 kHz）相对伴奏总和的信噪比（`vocal_to_accompaniment_db`）随段落变化，预警“副歌人声被淹没”。
3. **声场能量分布体检（P1）**：
   - 在 `qc` 中基于 7.1.4 12 声道功率统计 **前后比（Front/Rear）、左右偏心度（L/R Skew）、水平层 vs 天空层占比（Ear/Height Ratio）**，防止声场长期偏斜或天空声道过载。
4. **参考曲目对标分析（P2）（`mremix master match-ref scene.json ref.wav`）**：
   - 将当前渲染输出与用户提供的参考混音/母带按 Integrated LUFS 对齐后，比对 1/3 倍频程频谱斜率、低频/高频能量占比、LRA/PSR 动态范围与立体声宽度，输出人类可读的差异报告与平滑参数 EQ 建议（不自动修改场景）。
5. **局部声道时差与相位分析（空间 P0 / P1）**
   - [空间线索与对象提取](CLI.md#空间线索与对象提取)已提供可选的 `--spatial-cues` 和 `--spatial-events`。分别判断电平声像和时差的有效性，避免用低频主导的同相测量推断瞬态方向。既有 `directional_mono` 和 `directional_split` 继续使用前方模型。
   - `object extract` 支持从原曲与已有分轨中联合提取，自动范围到左右正侧方。前后和高度仍需手动编排。参见[合成片段验证](validation/spatial.md)。
   - P2 仍可扩展高 Side 能量及持续反相区间的独立告警、主频段标注和多模态时间线。当前只对分析窗提供相位、相关性与时差不可用的原因。

### 8.5 多模态感知分析与听觉审听协议（图像 + 音频切片，P2）

#### 设计动机与能力边界
纯数值 JSON 擅长给出精确标尺（LUFS、dBTP、相关性、平顶区间、截断 Hz），但在真实制作中存在两类天然盲区：
1. **全局形态与局部异常难以仅靠表格读全**：高维时频能量、削波分布、声像热区、多轨掩蔽冲突以及 7.1.4 声场偏移，在数千行 JSON 数组中极易漏看；
2. **仅凭元数据与统计量极易误判音乐内容与听感瑕疵**：例如低频占比高、扩散度大且动态健康的曲目既可能是厅堂实录器乐，也可能是“独奏弦乐 + 重型合成低音 + 宽立体声合唱 + 近场双耳 SFX”的现代电子跨界编曲；AI 分轨残留的高频金属水声、瞬态涂抹、反相发空、双耳叠双耳和音乐戏剧转折，必须依赖听觉确认。

当调用方为**具备图像和/或音频理解能力的多模态 Agent** 时，工具链应提供标准化的**诊断可视化图像**与**结构化审听音频切片**，形成“数值初筛 → 看图扫雷 → 切片直听定性 → 参数显式落盘”的协作闭环。

```mermaid
flowchart LR
    A["1. 数值初筛\n(scan / analyze / qc JSON)"] --> B["2. 视觉全局扫雷\n(mremix visualize 诊断图 PNG)"]
    A --> C["3. 听觉定向审听\n(mremix audition-pack 切片音频)"]
    B --> D["定位频谱断崖 / 反相红区\nITD 斑块 / 掩蔽热点"]
    C --> E["确认真实配器与曲式转折\n听辨分轨伪影与双耳定位"]
    D --> F["4. 显式决策落盘\n(prepare_spec / scene.json / recipe.json)"]
    E --> F
```

**必须遵守的四条隔离红线**：
1. **严格限定在只读诊断与审听层**：图像与审听切片属于派生观测视图，**严禁**写入 `scene.json`、`build.json` 或 `recipe.json`，`mremix run` 离线重放完全不依赖任何多模态模型或可视化产物；
2. **对纯文本 Agent 零退化**：所有硬性门禁、证据字段与计量结论仍完整保留在结构化 JSON 中，图像与音频切片仅按显式命令或开关生成；
3. **禁止“看名猜曲”与静默修改**：模型通过图音感知形成的判断（如识别出合唱轨、局部瞬态或高频金属水声），必须落实为显式命令（如追加 `vocals` 分轨、时间窗切轨、启用 `apollo_vocals` 或调 EQ/空间坐标），并经客观指标二次复核；
4. **独占发布与归档隔离**：所有可视化图像与切片通过 `mr_io::Outputs` 独占写入指定诊断目录，不进入 `mremix archive` 正式交付包。

#### 图像模态：标准化声学诊断图套件（`mremix visualize`）
新增只读诊断绘图命令 `mremix visualize <audio.wav|scene.json|qc.json> --panels <list> -o plots_dir/`（在现有 Python 推理/分析环境中离线生成 PNG，附带 `plots_manifest.json` 记录每张图的数据源哈希、时间范围与关键标注）：

| 诊断图面板 | 输入来源 | 可视化内容 | 重点解决的问题 |
| --- | --- | --- | --- |
| `spectrum`（语谱与带宽/削波图） | 工作源 / `scan.json` / `prepared.json` | 对数频率 STFT 语谱图（20 Hz–Nyquist），叠加 `cutoff_hz` 参考线、`<20 Hz` 次声能量带、满刻度与亚满刻度平顶时间标记 | 一眼分辨真全带宽 vs 假无损断崖、DSEE/Apollo 接缝是否自然、砖墙削波密集段位置 |
| `stereo`（时频声像与相位/ITD 热力图） | 立体声源 / 分轨 / `analyze` | 上下联轴展示：声像方位 `X(t, f)`、同相/相干相位差/扩散/反相四分类占比、`itd_events` 双耳时间差斑块与 `band_correlation` 曲线 | 避免居中重低音掩盖宽中频真相；快速定位局部双耳近场音效与连续反相雷区 |
| `dynamics`（响度、动态与过峰时间线） | `analyze --timeline` / `build.json` / `qc.json` | 400 ms Momentary、3 s Short-Term LUFS、PSR 曲线、四路渲染 `peak_hotspots` 红点、限幅 GR 包络与 `structure.json` 段落竖线 | 直观评估段落动态起伏是否被压扁、核查限幅仅在瞬态起效而非持续压平副歌 |
| `stems`（分轨能量与串音/掩蔽矩阵） | `stems_manifest.json` / `analyze --masking` | 各分轨分段落 LUFS 热力图、分轨与残差相关性矩阵、1/3 倍频程掩蔽冲突热点图 | 快速发现错分/空轨/高串音分轨，辅助决定保留、替换模型或启用 `debleed` / `stems restore` |
| `spatial`（7.1.4 声场与折混衰减图） | `qc.json` / `scene.json` | 7.1.4 水平层与天空层声道能量极坐标分布、前后/左右/高度占比条形图，以及 5.1/2.0/Mono 折混 1/3 倍频程相消曲线 | 检查声场长期偏斜、天空声道过载与单声道折混中高频塌陷 |

**视觉可读性规范**（面向 VLM 低误差读图）：
- 统一采用色盲友好、单调亮度色图（能量用 `viridis`/`magma`，对称声像与相关性用 `RdBu_r`）；
- 控制单图画幅与清晰字号（如 `1600×900` px，时间轴标 `mm:ss` 与秒数双刻度、频率轴标标准倍频程刻度、数值热区直接标注峰值文字），减少模型跨网格估算误差；
- 当输入曲目较长（> 3 分钟）时支持 `--start` / `--end` 或 `--section` 生成局部高分辨率放大图。

#### 音频模态：结构化审听切片协议（`mremix audition-pack`）
针对多模态音频模型单次输入文件体积与时长限制，新增只读切片导出命令 `mremix audition-pack <source|stems_dir|scene.json|compare> --mode <mode> -o pack_dir/`，自动生成轻量审听音频（可选 48 kHz WAV 或 192–256 kbps 立体声 MP3/Opus 副本）及索引 `audition_manifest.json`（含 `clip_id`、起止时间、`section`、是否等响对齐、`audition_gain_db` 及对应异常标签）：

1. **`overview`（曲式全景切片）**：
   - 在分轨前将工作源按 `structure.json` 段落或固定 25–35 s 窗（相邻保留 2 s 重叠，防止切碎过渡与 Drop）切分为有序短片段；
   - 让具备音频能力的模型在制定分轨计划前先完整听清**真实曲风、实际配器、人声/合唱存在性、情绪层次及局部 SFX 彩蛋**，从源头杜绝凭曲名或全局指标误判编曲。
2. **`hotspots`（异常与特殊事件聚焦切片）**：
   - 自动读取 `scan.json` / `analyze` / `qc.json` 中的 `peak_hotspots`、高反相区、`itd_events`、削波密集段或 `mono_fold_cancellation` 区间，围绕事件前后各留 2–4 s 导出聚焦切片；
   - 用于区分“刻意艺术效果（如近场声像、刻意失真）”与“需要修复的真实瑕疵（如削波破音、折混塌陷）”。
3. **`stems`（分轨纯度与修复抽检切片）**：
   - 对每个候选分轨自动选取其 RMS 最活跃的 1–2 个 10–15 s 段落，成对导出目标轨与互补残差（以及 `stems restore` 修复前/后等响对照），供模型直接听辨高频金属水声、齿音撕裂、串音残留与瞬态涂抹。
4. **`render`（多端渲染与等响 A/B/Delta 验收切片）**：
   - 围绕关键段落（引子、主歌、副歌/Drop、特殊空间事件、尾奏）导出 `room-binaural`、`saf-binaural`、2.0 / Mono 折混，以及基于 `compare --match-lufs --export-delta` 的原曲 vs Atmos 双耳等响对照与差值轨；
   - **声道保真约束**：除明确标为 `mono` 折混检查的切片外，所有审听切片必须**严格保持原始双声道立体声/双耳声像**，禁止编码器启用 Joint Stereo 破坏相位或静默下混单声道（使用 MP3 时强制 `-joint_stereo 0` 或采用无损/高码率独立双通道封装）。

#### 多模态分析记录沉淀
- 每次审听后，可将选区内的相对时间、声像与音色判断、待复测项写入工程目录的 `audition_notes.json`，并记录 `plots_manifest` 和 `audition_manifest` 的哈希，供多轮迭代与人工复核。工作笔记留在仓库外，不参与 `recipe.json` 规范哈希计算。

---

## 9. 工程性能与多规格交付（P2）

### 9.1 确定性多核并行化

当前采用标准库作用域线程和[单次命令并发上限](CLI.md#文件与进程约定)。各阶段共享预算，工作线程内部的嵌套计算按顺序执行。外部渲染器有独立线程池，因此要[实测整条命令](DEVELOPMENT.md#新旧版本配对测试)的收益。

1. **四路渲染与 QC**。同一轮的渲染与计量可以并行，峰值和告警按固定顺序合并。各轮之间保留增益求解依赖。QC 从冻结资料独立重建，按后端完成成品、静音 LFE 和基线对照，并在取得 Triple Balance 参考后进行编码回测。
2. **独立对象 DSP**。没有处理后侧链依赖和前方回送的对象链可提前处理。组处理、推子、Aux 发送和日志保留原有顺序。
3. **STFT 分解**。HPSS 按声部提取瞬态。Wiener 两轮分别按半窗步长划分互不重叠的输出区间，保留边缘上下文和原始累加顺序。空间提取仍使用原路径。

### 9.2 多规格母版联动交付

- 新增 `mremix export-stereo <master.adm.wav|scene.json> -o stereo.wav`：基于同一冻结场景，支持按 **Apple Digital Masters (-16 LUFS / -1.0 dBTP)**、**Streaming (-14 LUFS / -1.0 dBTP)** 或 **CD 16-bit（含高通 TPDF / F-weighted 心理声学 Noise Shaping Dither）** 导出配套 2.0 发行母版，并附带与 Atmos 版本的响度/频谱/相关性对标报告。
- 可选支持基于 `dsee-compat`（`pcm + 96000` + `postprocess combined --mix auto`）导出 96 kHz 2.0 Hi-Res 副产品试听版（与 48 kHz Atmos 主母版清晰分离，不混用配方哈希）。

---

## 10. CLI 扩展总览与回归测试矩阵

### 10.1 分期 CLI 接口速查

| 阶段 | 命令示例 | 所属分期 |
| --- | --- | --- |
| 源体检 | `mremix scan input.mp3 --provenance prov.json -o scan.json`（新增 `bandwidth_limited`、`declick`、`dehum`、`azimuth` 证据） | P2 |
| 源预处理 & 超分 | `mremix prepare source.wav --scan scan.json --dsee mp3128 -o prepared`（强制联跑 `postprocess combined --mix auto` + 自动移频点 + 零偏移裁切） | P2 |
| 次声处理 | `mremix prepare source.wav --scan scan.json --highpass 20 --highpass-order 4 -o prepared` | P1 |
| 去削波 | `mremix prepare source.wav --scan scan.json --declip-method ar -o repaired` | P2，已实现 |
| 其他源修复 | `mremix prepare source.wav --scan scan.json --declick --dehum --fix-azimuth -o repaired` | P2 |
| AI 单轨修复 | `mremix stems restore vocals.wav --model apollo_vocals --postprocess auto -o vocals_restored.wav` | P2，已实现 |
| 双分辨率分解 | `mremix decompose frozen/stems_manifest.json --method multichannel_wiener_transient -o split-hpss` | P2，已实现 |
| 核心 DSP | `mremix dsp eq ... --channel-mode side --slope 24 --phase linear` / `mremix dsp dynamic-eq ... --engine svf --ratio 3` / `mremix dsp compressor ... --detector rms --knee-db 6 --sc-highpass 90 --mix 0.5` | P0 |
| 进阶 DSP | `mremix dsp multiband` / `mremix dsp resonance` / `mremix dsp gate` / `mremix dsp debleed` / `mremix dsp align` / `mremix dsp bass-mono` / `mremix dsp decorrelate` / `mremix dsp harmonic_bass` | P1 |
| 参数自动化 | `mremix automation shelf.json --object vocal --index 0 --parameter gain_db --value 2 --section chorus_1 --section-only -o brighter.json` | P1 |
| 空间效果与延尾 | `mremix aux reverb` / `mremix aux delay` / `mremix scene tail` | P1 |
| 轨迹、尺寸与切轨 | `mremix object trajectory --kind arc\|orbit\|pendulum` / `mremix object set --extent-xyz 0.6,0.2,0.1` / `mremix stems slice` | P2 |
| LFE 增强 | `mremix lfe crossover ... --mode lr4_complementary` / `mremix lfe align --band 30,100` / `mremix lfe phase --allpass-hz 65` / `mremix lfe limit` | P1 |
| 母带限幅 | `mremix master limit scene.json --mode render_aware_tp --fast-release-ms 25 --release-ms 160 --soft-clip-db 1.5 -o limited.json` | P0 |
| 分析与试听 | `mremix preview scene.json --match-lufs -18` / `mremix compare A.wav B.wav --match-lufs --export-delta d.wav` / `mremix analyze scene.json --timeline` / `mremix qc release.adm.wav --timeline` | P1 |
| 高级与多模态诊断 | `mremix analyze scene.json --masking vocals,guitar` / `mremix master match-ref` / `mremix visualize` / `mremix audition-pack` | P2 |

### 10.2 回归与验收门禁要求

按功能所属阶段验收。P1 在历史与时序测试之外，复测 118 个对象的上限、延尾与四路校准、折混告警、曲线与缓存一致性、IR 迁移重放及拒绝缺失或损坏的归档。

1. **历史配方零破坏回归**：现有 `crates/cli/tests/pipeline.rs` 与全部历史 v2 / M0 配方在升级后逐字节哈希不变（`adm_sha256`、`pcm_sha256`、`spec_sha256` 全部一致）。
2. **时序与补偿**　P0、P1 用脉冲验证 FIR 和前瞻处理的算法延迟已补偿。P2 再验证 DSEE 裁切和零偏移。
3. **渲染感知限幅**　局部预算充足时应在四轮内满足项目上限。局部预算用尽时保留包络、静态补足。若仍超限则保留失败报告，拒绝导出配方。
4. **`dsee-compat` 端到端集成测试（P2，可选本地资源）**：
   - 使用 16 kHz 低通滤波构造的模拟有损测试音频，验证 `scan` 准确识别 `cutoff_hz ≈ 16000` 并确认 `bandwidth_limited`；
   - 验证 `prepare --dsee mp3128` 产出与输入精确等长、200 Hz–8 kHz 相关性 `> 0.9999`、交叉点以下保持原高比特动态精度、且未安装 `dsee-compat` 或缺少资源时清晰报退出码 2；
   - 验证完整无损测试音频（22 kHz 有效带宽）不会误触发 `bandwidth_limited`，且显式强开被门禁拦截。
5. **确定性多核一致性测试（P2）**。用 `--jobs 1` 和默认调度执行同一复杂多对象场景，比较最终 PCM、ADM 摘要及构建和 QC 报告。
6. **多模态诊断与时间窗切轨回归测试（P2）**：
   - 验证 `stems slice` 产出的目标时间窗与互补残差逐样本相加重构误差 `< 1e-6`，且单通道提取不影响原冻结源哈希；
   - 验证含人工 `0.58 ms` ITD 的合成测试信号被 `itd_events` 准确检出（时间与延迟误差在规定容差内）；
   - 验证 `visualize` 与 `audition-pack` 仅执行只读派生、独占创建输出目录、切片重叠边界与等响标注准确、且不改变任何 `scene.json` / `recipe.json` 哈希。
