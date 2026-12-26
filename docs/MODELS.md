# 分轨模型与运行环境

本文说明锁定模型的校验、用途、来源和恢复方法。日常分轨命令见 [CLI 使用手册](CLI.md#2-分层分轨)。

[基础模型锁](../tools/mremix-triage/models.lock.json) 与 [扩展模型锁](../tools/mremix-triage/candidates.lock.json) 合计 72 个分轨模型、3 个 [Apollo 单轨修复模型](CLI.md#apollo-单轨修复)和 2 个曲式组件。权重、虚拟环境和音乐保存在仓库外。

## 设备选择

`separate`、`triage`、`stems restore`、`models test` 默认 `--device auto`。选择只影响本次推理。冻结、场景编辑与 v2 重放不执行模型。

| 参数 | 行为 |
|---|---|
| `--device auto` | Apple Silicon 优先 MLX，其次 MPS。带可用 NVIDIA 或 AMD 加速器的 PyTorch 环境分别选择 CUDA 或 ROCm。无可用加速器时退出码 2 |
| `--allow-cpu-fallback` | 仅用于自动选择。没有可用加速器时可选 CPU，报告标记 `cpu_fallback: true` |
| `--device cpu` | 明确要求 PyTorch CPU，报告标记 `cpu_fallback: false` |
| `--device mlx` | 要求 MLX Metal 全模型前向。使用原有 [macOS arm64 依赖锁](../tools/mremix-triage/requirements-macos-arm64.txt) |
| `--device cuda` / `rocm` / `mps` | 分别要求 CUDA、HIP 或 Apple MPS 的 PyTorch 前向。ROCm 在 Torch 内部使用 cuda 设备名，报告保留 rocm |

显式指定设备时不能附加回退开关。校验失败、预热失败、显存不足或前向异常都会停止，不会自动换设备重试。该策略约束模型推理，WAV 读写、重采样等仍使用主机处理器。

PyTorch 路径使用 [独立依赖清单](../tools/mremix-triage/requirements-torch.txt)，不检查 MLX 包或曲式权重。先为目标平台安装匹配的 Torch 构建，再在同一解释器中安装清单依赖。允许 Torch 的本地版本后缀，实际构建版本会写入报告。MLX 环境已包含 PyTorch 路径所需依赖，可复用原环境。

```sh
uv pip install --python "$MREMIX_PYTHON" -r tools/mremix-triage/requirements-torch.txt
mremix models verify six_stem_alt --offline
mremix models test six_stem_alt --device cuda --offline
mremix separate source.wav --model six_stem_alt --device cuda -o band
```

`models verify` 默认只校验锁定文件的大小与 SHA-256。为 `models info` 或 `models verify` 指定设备可同时检查运行环境；`models test` 执行合成信号与静音前向测试。`--group pymss` 包含分轨与修复模型，排除 MLX 专用的曲式组件。建议先按模型名测试，CPU 测试整组可能耗时很长。

分轨报告的 `branches[]`、修复和模型测试报告的 `inference` 记录 `requested_device`、`device`、`cpu_fallback`、`backend`、`precision`、`runtime`（依赖清单摘要）与 `versions`。分轨来源随冻结清单保存。不同后端可能得到不同 PCM，重放使用已冻结的版本。清单中的 `mlx_tested` 只反映原有 MLX 验证记录。

## 运行与检查

在仓库根目录执行。先按 [CLI 使用手册](CLI.md#本机构建) 设置 `MREMIX_MODEL_DIR` 和 `MREMIX_PYTHON`，模型目录与运行环境分别存放。默认检查只读文件，不联网、不下载。`MREMIX_MODEL_DIR` 未设置或目录缺失时停止。

```sh
TOOLS=tools/mremix-triage
"$MREMIX_PYTHON" -B "$TOOLS/models.py"
"$MREMIX_PYTHON" -B "$TOOLS/models.py" --smoke
```

可加 `--report <新文件.json>` 保留结果，已存在的报告不会被覆盖。[模型清单](../tools/mremix-triage/models.lock.json) 以 `MREMIX_MODEL_DIR` 为根记录相对路径、字节数、SHA-256、输出标签与推理参数。模型迁移到其他卷时设置该变量即可。只校验文件时可用普通 Python 3.12。完整测试另需 FFmpeg 及[已锁定的 macOS arm64 依赖](../tools/mremix-triage/requirements-macos-arm64.txt)。

## 基础模型

| 清单键 | 模型 | 用途与注意事项 |
| --- | --- | --- |
| `vocals` | BS-Roformer-Resurrection | 人声候选，`other` 为输入减去预测人声 |
| `instrumental` | Mel-Band Roformer FV7Z Gabox | 伴奏候选，保留原始标签 `Instrumental` 和 `Vocals` |
| `lead_back` | Mel-Band Roformer Karaoke Becruily | 在人声分支上试分主唱与和声。[原模型输出名](https://huggingface.co/becruily/mel-band-roformer-karaoke/blob/main/config_karaoke_becruily.yaml) 为 `Vocals` 和 `Instrumental`，后者可能含伴奏泄漏，须试听后才能标作和声 |
| `dry_wet` | Anvuew Less Aggressive 18.8050 | 立体声去混响，预测 `noreverb`，`reverb` 由差分得到 |
| `six_stem` | BS-Roformer-SW | bass、drums、other、vocals、guitar、piano |
| `six_stem_alt` | HTDemucs4_6stems | 六轨对照，头两路顺序与上行相反，按名称读取 |
| `drums` | MDX23C-DrumSep-aufr33-jarredou | kick、snare、toms、hh、ride、crash |
| `strings`、`synth` | MVSep BS Mega | 按需使用的两个单乐器模型 |
| `demix`、`structure` | HTDemucs 四轨与 Harmonix 八折集成 | 为曲式估计生成四路输入，输出 BPM、拍点、小节和段落 |

[models.py](../tools/mremix-triage/models.py) 的 `open_separator(name)` 提供已校验的 `pymss` 上下文。调用 `sep.separate` 需传入 44,100 Hz 的 `float32` 数组，形状为 `(2, frames)`，返回各轨 `(frames, 2)`。工作源保持 44.1 或 48 kHz。模型与工作源同率时，MLX 和 PyTorch 都直接使用原始浮点样本，报告中的 `resampler` 为 `null`。异率模型支路用 soxr VHQ 往返转换，输出与工作源等长。44.1 kHz Apollo 需要支持该采样率的 `dsee-compat postprocess`。`predicted` 列出网络直接输出的声部，其余输出来自互补差分。`structure(path)` 使用已准备的本地四轨模型和八组曲式权重，禁用临时转换。

## 验证范围

- 在 M4 Pro 上，六轨 HTDemucs 在 MLX FP16 的合成片段测试中产生 NaN，pymss 后处理将其写成全零。各分轨后端统一使用 FP32、批量 1、关闭输出归一。单独运行第三方 CLI 不会继承这里的配置。
- `--smoke` 对每个分轨模型检查实际 MLX 前向结果、静音输入、输出标签、有限性和 48 kHz 往返帧数。对曲式模型运行 16 秒、120 BPM 的合成节拍，检查拍点和段落。通过这些测试无法证明音乐分离质量、声像可移动性或完整时间对齐。
- 测试只生成临时合成音频。仓库不保存模型、音乐文件或虚拟环境，避免重复占用空间。

## 模型来源与恢复

1. 以 [pymss 2.6.0](https://pypi.org/project/pymss/2.6.0/) 随包目录为准。分轨权重和配置从 [ModelScope 官方模型仓库](https://www.modelscope.cn/models/pymss-project/pymss-models) 取得并按摘要核对。清单中 `pymss_weights_revision` 指向 [Hugging Face 对应版本](https://huggingface.co/pymss-project/pymss-models/tree/23fe75f578e55faf00d3dd8135553af7c131a1d9)。缺失时按清单的 `id` 单独下载到 `$MREMIX_MODEL_DIR/pymss`，不要下载全库。
2. 曲式模型从 [all-in-one-mlx 固定版本的权重目录](https://github.com/ssmall256/all-in-one-mlx/tree/da5f3474503fde41860b454a48bc9e7899cd5dfa/mlx-weights) 取得，按清单恢复八对 NPZ/YAML。
3. 通过 `mremix models fetch demix` 可从校验过的原始权重重新生成锁定的转换件。曲式预分轨复用了已有的 `955717e8-8726e21a.th`，用 [demucs-mlx](https://github.com/ssmall256/demucs-mlx) 1.4.14 的受限加载器和转换器生成 `demucs-mlx/htdemucs.safetensors` 及配套 JSON。原始权重哈希在 `converted_from` 内。恢复时复用锁定的配置字节并检查张量文件哈希。
4. 重建运行环境时，用 `uv venv --python 3.12` 创建新环境并用 `uv pip install --python <新环境的Python> -r tools/mremix-triage/requirements-macos-arm64.txt` 安装依赖。重新执行离线校验和合成测试后再投入使用。

## 模型许可

本仓库只记录模型的来源、文件名和摘要，不分发权重，MIT License 也不覆盖模型。锁定的 pymss 汇总仓库整体标为 Apache-2.0，但部分作者仓库给同一文件标注了更严格的条款。使用前请自行核对，有冲突时建议以作者的声明为准。

下表记录了 2026-12-24 查得的作者标注。四个模型的 `.ckpt` 权重 SHA-256 均与模型锁一致。作者仓库中的 YAML 配置可能与锁定版本不同，请按模型锁中的路径、大小和摘要恢复配置。

| 清单键 | 作者仓库 | 标注的许可证 |
|---|---|---|
| `apollo_vocals` | [baicai1145/Apollo-vocal-msst](https://huggingface.co/baicai1145/Apollo-vocal-msst) | CC-BY-NC-SA-4.0，**禁止商用** |
| `karaoke_gilliaan` | [gilliaan/Stem-Separation-Models](https://huggingface.co/gilliaan/Stem-Separation-Models) | CC-BY-NC-SA-4.0，**禁止商用** |
| `dry_wet` | [anvuew/dereverb_mel_band_roformer](https://huggingface.co/anvuew/dereverb_mel_band_roformer) | GPL-3.0 |
| `dry_bs` | [anvuew/dereverb_bs_roformer](https://huggingface.co/anvuew/dereverb_bs_roformer) | GPL-3.0 |

- 三个 Apollo 模型所用架构的[上游项目](https://github.com/JusperLee/Apollo)采用 CC-BY-SA-4.0。
- [becruily](https://huggingface.co/becruily)、[pcunwa](https://huggingface.co/pcunwa)、[GaboxR67](https://huggingface.co/GaboxR67/MelBandRoformers) 和 [MVSep Mega 53](https://huggingface.co/noblebarkrr/BS-Roformer-MVSep-Mega-53-stems) 的对应仓库未在元数据中标注许可证。
- 其余模型没有逐一核实。未列入上表不代表没有限制。

## 首次运行记录

[2026-12-16 合成信号验证](validation/m0-models-m4-pro.json) 使用 Python 3.12.12、MLX 0.32.5、PyTorch 2.15.0 和 Apple M4 Pro。9 个分轨模型的逐项测试使用相同的 96,037 帧立体声输入，模型侧均为 88,234 帧，重采样返回原帧数。曲式测试识别出 120 BPM、31 个拍点和 8 个小节起点。该结果只验证链路可运行。

曲式前端的四轨 HTDemucs 由既有 Torch 权重转换，转换环境为 PyTorch 2.9.1、MLX 0.32.4、demucs-mlx 1.4.14，配套配置未声明通过转换器内置验证。另用 4 秒立体声噪声对照源网络与转换后的 MLX 网络，最大绝对样本差约 8.73 × 10⁻⁵，平均绝对差约 4.33 × 10⁻⁶。该网络仅用于曲式估计。
