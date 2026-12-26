# 阶段 1–3：工作源准备、分层分轨、修复与冻结分解

严格按照阶段 0 产出的重混蓝图执行本阶段，确保上游音频干净、帧对齐且可逐采样无损重构。

---

## 阶段 1：工作源与证据驱动预处理

`mremix` 原生支持 **44.1 和 48 kHz 立体声 WAV**。外部分轨应与工程同率等长并提前对齐。异率分轨需显式执行 `mremix resample stem.wav --rate 44100 -o aligned.wav`，目标采样率按工作源选择。

### 原生制作流程

```sh
mremix scan source.wav -o scan.json
mremix prepare source.wav --scan scan.json -o prepared
# 内置曲式仅支持 --device auto|mlx；无 MLX 或手工标注时可用 --from-json 免推理导入（与 --device 互斥）
mremix structure prepared/clean_source.wav -o structure.json
# mremix structure prepared/clean_source.wav --from-json annotations.json -o structure.json
```

> 其他采样率需显式选择 `resample --rate 44100` 或 `--rate 48000`，再用 `scan --provenance` 关联原始输入。注意部分 HLS 分片 `mp4f` 容器的 `.m4a` 在解码时可能发生提前截断，解包后务必核对总时长与帧数完整一致。

### 按确认证据启用 `prepare` 处理

`prepare` 默认全旁路，每项处理都要求 `scan.json` 中存在对应的 `confirmed: true` 证据（原始真峰值 > 0 dBTP 本身不会自动触发去削波）：

| 开关 | 说明 |
| --- | --- |
| `--declip` / `--declip-method hermite\|ar` | 默认三次 Hermite；`ar` 使用 16 阶 Burg 预测并安全回退 Hermite，支持 `hard_fullscale` 与 `sub_fullscale_limiter` 亚满刻度平顶 |
| `--remove-dc` | 去除已确认的直流偏置 |
| `--highpass <1..25>` + `--highpass-order <1\|2\|4\|linear>` | 次声高通（`linear` 为 16385 抽头延迟补偿 FIR） |
| `--balance-db=L,R` | 需在 `scan` 时提供已对齐的 `--balance-reference` |

### 44.1 kHz 削波源

先在原采样率下处理确认的削波。44.1 kHz 工程不传 `--resample`。需要沿用旧的 48 kHz 工作源流程时才加该选项，先去削波和去直流，再转至 48 kHz。

```sh
mremix scan input_44k1.wav -o scan_44k1.json
mremix prepare input_44k1.wav --scan scan_44k1.json --declip-method ar --dry-run --json
mremix prepare input_44k1.wav --scan scan_44k1.json --declip-method ar -o prepared
```

检查 `prepared/prepared.json` 中的 `applied.declip`、`declip_method`、`declip_ar.repaired`、`declip_ar.hermite_fallback` 与 `declip_skipped`；重建后的浮点工作源可能高于 0 dBFS，试听或转定点前注意余量。注意：方波等合成音可能触发平顶判据，务必结合审听决定是否开启去削波。

---

## 阶段 2：分层分轨、串音净化与 Apollo 单轨修复

### 推理设备选择与模型核验

`separate`、`triage`、`stems restore`、`models test`（以及可选的 `models verify`/`models info`）支持 `--device auto|mlx|cuda|rocm|mps|cpu`：
- **默认 `--device auto`**：Apple Silicon 优先 MLX，其次 MPS；NVIDIA / AMD 分别选 CUDA / ROCm；**无可用加速器时直接退出码 `2`，默认禁止回退 CPU**。
- **仅用户明确允许 CPU 时**：使用 `--device cpu` 或 `--device auto --allow-cpu-fallback`（显式指定设备时禁止同时加 `--allow-cpu-fallback`，运行失败即停止，不自动换设备重试）。
- **分轨与修复 `--dry-run`**：校验设备、依赖与权重哈希，不执行网络前向。PyTorch 平台核验模型时使用 `--group pymss`（排除 MLX 专用的曲式权重）；若已有高质量外部分轨，也可跳过本地分轨，直接在阶段 3 通过 `id=file.wav` 导入冻结。

```sh
mremix models list --json
# MLX 全套核验用 --group all；PyTorch 平台用 --group pymss（排除 MLX 曲式权重）
mremix models verify --group pymss --offline
# 单步分离（必要时加 --device cuda|rocm|mps|mlx；默认 auto）
mremix separate prepared/clean_source.wav --model vocals -o voice
mremix stems analyze voice --stem vocals_vocals --json
mremix separate voice/vocals.wav --model lead_back -o layers
# 按顺序批量分支（triage 自动将已有 vocals 喂给 lead_back/dry_wet，将 six_stem 鼓轨喂给 drums）
mremix triage --prepared prepared/prepared.json --models six_stem,drums -o band
mremix stems list layers --json
mremix stems list band --json
```

常用基础模型键（全部统一以所选后端的 FP32、batch=1、关闭输出归一运行，按名称而非轨号读取）：
- `vocals`（人声）→ 子分支 `lead_back`（主唱/和声候选）、`dry_wet`（`noreverb` 与差分 `reverb`）
- `instrumental`（伴奏对照）
- `six_stem`（`bass`, `drums`, `other`, `vocals`, `guitar`, `piano`）与 `six_stem_alt`（对照）
- `drums`（`kick`, `snare`, `toms`, `hh`, `ride`, `crash`）
- 按需单乐器：`strings`、`synth`

**分轨质检红线**：
- 必须用 `stems analyze` 与实际试听核对候选轨与残差的相关性、有效频带和串音。
- `lead_back` 输出的 `Instrumental` 往往混有伴奏泄漏，**必须试听确认干净后**才能当作纯和声使用。
- 禁止把同一信号的父轨、子轨或两个模型的同类估计重复送入同一套分解先验。

### 分轨串音数学净化（实战高频技巧）

抽听单轨若发现明显串音（例如 `strings` 中串入前半段木吉他，或人声轨残余明显乐器），优先用减法生成净化外置轨：

```sh
mremix stems combine strings_strings.wav six_stem_guitar.wav \
  --method subtract -o strings_clean.wav
# 也支持 --method blend --weight 0.6 或 --method add
```

净化后的 WAV 以 `名称=路径.wav` 形式在阶段 3 冻结时导入。

### Apollo 单轨带宽与伪影修复（按需）

仅用于有损压缩伪影明显或高频受损的 44.1 或 48 kHz 立体声单轨（`apollo_vocals` / `apollo_uni` / `apollo_mp3`）。44.1 kHz 需使用已支持该采样率的独立 `dsee-compat postprocess`。

```sh
mremix models verify --group restoration --offline
mremix stems restore vocal.wav --model apollo_vocals --postprocess auto \
  --offline --report restoration.json -o vocal_restored.wav
```

- 核查 `restoration.json`：12 kHz 以下保留原轨，200 Hz–8 kHz 保护频段零延迟相关性应 > 0.9999、功率变化 < 1%；若 `warnings` 或 `postprocess.auto_mix.reason` 提示回退为零，说明该轨不适合修复。
- 用 `mremix compare vocal.wav vocal_restored.wav --match-lufs` 试听确认正面收益后，再作为具名外置轨冻结（后续配方重放不再依赖 Apollo 或 `dsee-compat`）。

---

## 阶段 3：冻结清单与联合分解

### 冻结分轨

依次传入工作源目录、父分支目录、子分支目录及外部具名轨（`id=file.wav`）：

```sh
mremix stems freeze prepared voice layers band strings_clean=strings_clean.wav \
  --structure structure.json \
  --select lead_back_vocals,six_stem_guitar,six_stem_bass,drums_kick,drums_snare,drums_hh,strings_clean \
  -o frozen
mremix stems list frozen --json
```

> **重要避坑**：一旦传了 `--select`，**所有**想入选的外部具名轨（如 `strings_clean`）也必须在 `--select` 中显式列出，否则会被标为 `unselected`！

可选启发式校准：用 `mremix stems calibrate known_target.wav known_background.wav -o cal.json` 后配合 `stems freeze --calibration cal.json` 辅助评估泄漏（自动准入要求分数 ≥ 0.35、≥ −52 LUFS 且为直接预测）。

### 联合分解与前方残差核验

```sh
# 常规分解（默认 multichannel_wiener；可选 joint_power_mask / complex_consistency）
mremix decompose frozen/stems_manifest.json --method multichannel_wiener --work-dir "$WORK" -o split
mremix residual frozen/stems_manifest.json --method multichannel_wiener -o front.wav
mremix analyze front.wav --json
```

**何时改用 HPSS 双分辨率联合分解 (`multichannel_wiener_transient`)**：
- 当强鼓点、拨弦起音与弦乐/合成器持续音高度重叠，常规 4096 窗产生明显起音前泄漏（pre-echo / transient smear）时，改用 `multichannel_wiener_transient`（瞬态走 1024 窗 / 512 步长，稳态谐波走 4096 窗 / 2048 步长）。
- **一致性铁律**：`decompose`、`residual` 与阶段 4 的 `scene init --method` 必须指定同一分解方法与同一声部集合。

**阶段 3 退出门禁**：
- 查看 `split/decomposition.json`：`max_reconstruction_error < 1e-6`（注意重构精度仅证明无信号丢失/重复，不能替代声部纯度听感检查）；
- 检查 `front.wav`：确认未被抽走的能量合理留在前方残差中，无异常缺失或双倍叠加。
