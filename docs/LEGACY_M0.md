# M0 实验与历史重放

本文保留 M0 阶段的分解对照、多声部试听实验和专用写入工具，用于重放历史工程。新工程使用 [`mremix` 分步工作流](CLI.md#分步工作流)。

以下命令在仓库根目录执行，`MREMIX_PYTHON` 指向[锁定的 Python 环境](MODELS.md#模型来源与恢复)。

## 对照三种分解方法

[decompose.py](../tools/validation/decompose.py) 从已对齐的立体声文件中估计一个待移动声部。第一个参数是混音，第二个是目标声部先验，其余是与目标同层的其他声部先验。禁止把同一信号的父轨、子轨和多个模型的同类估计重复送入。输入须为 48 kHz、双声道、完全等长。输出目录必须尚未存在。

```sh
"$MREMIX_PYTHON" -B tools/validation/decompose.py mix.wav target.wav vocals.wav bass.wav drums.wav other.wav --out audition
"$MREMIX_PYTHON" -B -m unittest discover -s tools/validation -v
```

三个结果是同一声部的备选版本，分别采用联合功率掩码、复频谱一致性修正和双通道 Wiener 滤波。使用周期平方根 Hann 窗、4,096 点 FFT 和 2,048 帧步长。Wiener 矩阵使用 5 帧 × 3 个频点的邻域，在对角线上加迹的 0.0001 倍和 1e-12，保持静音附近的可逆性。保留两帧上下文，批量边界不改结果。

每个版本分别用混音减去对应的浮点结果得到前方残差。60–120 Hz 与 19–20 kHz 用余弦过渡，最低频与模型带宽外的成分留在前方。程序在空间移动、量化和母带处理前验证加法重构，输出 32 位浮点 WAV，试听时注意预留余量。重构精度不能用作声部纯度或艺术偏好的判据。

## 多声部试听实验

[多声部分解](../tools/validation/multistem.py) 用共享的双通道 Wiener 协方差矩阵同时估计多个声部。把单一目标重复分解成多组独立混音容易产生互相覆盖的部分。这里把尚未解释的复数频谱也计入协方差，最后在时域求一次立体声残差。居中人声只取指定声部的共同成分，保留左右差分。形成中置单轨时乘以 √2，检查重构时按相同系数折回左右。

[Rust 离线写入工具](../tools/validation/scene-writer/src/main.rs) 接收位置计划和单轨对象 PCM。它支持正上半空间的静态点对象与按 512 帧对齐的坐标斜坡。写入前校验路径与时间范围，写入时九路全频床逐码为零，LFE 可接入独立编排，所有有声轨使用确定性 TPDF 和 24 位量化。用严格模式读回每个目标坐标、斜坡起点和持续时间，全部相符后才安装输出。拒绝覆盖现有文件。

### 为 LFE 设计独立节奏

新混音先确定低频的音乐作用，再决定每段的力度和留白。分解重构误差用于追查信号是否丢失或重复，艺术评价关注重音、段落反差、低音的清晰度和空间定位。上一版可作为关掉 LFE 的对照。

[低频编排](../tools/validation/lfe.py) 从冻结的底鼓、贝斯和小节位置生成单声道效果。底鼓触发短包络，贝斯在重拍让位。小节重拍与指定的乐段入口可叠加两种强度的下滑音，起始相位按当前鼓声对齐。最后滤除次声和带外分量，按输出采样率设置相对延时。对照时保留其余声部的音频、位置和电平。

配方中的 `lfe.kick_id` 指向冻结底鼓轨，贝斯取自 `priors.bass`。`lfe.parameters` 记录从秒到线性增益的折线 `automation`、段落重音 `accents`、保证数字静音的区间 `silent_s`、分路增益、检测参数、音高范围及 48 kHz 下的 `delay_samples`。这些值由具体素材确定。低频在不同渲染器上的相位关系可能不同，复测时要分别比较各端开关 LFE 前后的固定增益输出。双耳试听副本另行做整曲等响。

### 重放已记录的实验

在仓库根目录执行。使用 Rust 1.98 和[锁定的 Python 3.12 环境](MODELS.md#模型来源与恢复)。将 `BASE` 指向冻结的 M0 输入目录，`MIX` 指向实验成品目录。`CARGO_TARGET_DIR` 按 [CLI 使用手册](CLI.md#本机构建) 设置。以下示例另存一份重放结果。

```sh
test -d "$CARGO_TARGET_DIR" || exit 2
WRITER=tools/validation/scene-writer/Cargo.toml
cargo +1.98.0 build --release --locked --manifest-path "$WRITER"
"$MREMIX_PYTHON" -B tools/validation/replay_ensemble.py "$BASE/stems_manifest.json" \
  "$MIX/reports/recipe.json" "$MIX/reports/scene.json" "$MIX/replay.adm.wav" \
  --writer "$CARGO_TARGET_DIR/release/mremix-scene"
```

[重放工具](../tools/validation/replay_ensemble.py) 只接受绑定清单、声部顺序和场景哈希的 M0 试听配方。它会核对输入文件并比较最终 ADM 的 SHA-256。声部分组与轨迹来自本次人工设计，未改变清单中的正式准入状态。校验跨平台一致性需在相应环境单独重放。个人 HRTF 在渲染阶段加载，不写入场景。

### 单独调用写入工具

位置 JSON 的顶层字段有 `name`、`frames`、`sample_rate`（固定 48000）、`gain_db`、`dither_seed`、`objects` 和可选的 `lfe_input`。每个对象包含 `name`、`xyz` 及可选的 `moves` 数组。每次移动给出 `sample`、`ramp_samples` 和目标 `xyz`。标准输入为 32 位小端交错浮点数，每帧依次给出对象在数组中的采样值，无文件头。`lfe_input: true` 时每帧最后追加一个母带增益前的单声道 LFE 样本，写入固定床第 4 轨。省略或关闭时沿用纯对象输入。LFE 使用独立抖动序列，开启后不改变原有对象码字。

```sh
"$CARGO_TARGET_DIR/release/mremix-scene" scene.json output.adm.wav < objects.f32le
cargo +1.98.0 test --release --locked --manifest-path "$WRITER"
cargo +1.98.0 clippy --release --locked --all-targets --manifest-path "$WRITER" -- -D warnings
"$MREMIX_PYTHON" -B -m unittest discover -s tools/validation -v
```
