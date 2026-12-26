# 开发与回归测试

以下命令在仓库根目录执行。环境变量和本机资源见 [CLI 使用手册](CLI.md#本机构建)。`cargo test --workspace` 中有几项预处理测试会调用 `mdrmeter` 和 Python 环境里的 SoundFile、soxr，缺少时会失败，[外部工具](CLI.md#外部工具)须在 PATH 中或由环境变量指定。带 `--include-ignored` 的完整测试还需要 macOS arm64、FFmpeg 和监听资源。Apollo 用例需要在 `MREMIX_MODEL_DIR` 中备好 `apollo_vocals`，并配置 MLX 环境及 `dsee-compat`。

## 回归测试

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --release --locked --workspace
cargo test --release --locked --test pipeline -- --include-ignored
cargo test --release --locked --test spatial -- --include-ignored
cargo test --release --locked --manifest-path tools/validation/scene-writer/Cargo.toml
"$MREMIX_PYTHON" -B -m unittest discover -s tools/validation -q
```

包含忽略项的 pipeline 测试会实际调用本机渲染、计量和个人监听资源。测试生成临时合成音频，结束后自动清理。

## 分阶段计时

用 release 构建运行实际命令。`MREMIX_PROFILE=1` 在 stderr 打印调用树和按自身耗时排序的热点，设为文件路径还会写入完整 JSON。未设置、空值、`0` 或 `false` 关闭探针。计时文件独占创建，每次调用应使用新路径，并与音频、构建报告和 QC 报告分开。

```sh
trace=$(mktemp -d "$MREMIX_WORK_DIR/profile.XXXXXXXX")
MREMIX_PROFILE="$trace/01-compile.json" mremix compile spec.json \
  --work-dir "$MREMIX_WORK_DIR" --peak-hotspots 10 \
  -o "$trace/master.adm.wav" --report "$trace/build.json"
MREMIX_PROFILE="$trace/02-qc.json" mremix qc "$trace/master.adm.wav" \
  --work-dir "$MREMIX_WORK_DIR" --build-report "$trace/build.json" \
  --timeline --peak-hotspots 10 -o "$trace/qc.json"
```

`total_ms` 计入命令执行和外部进程等待，排除 CLI 参数解析、最终计时报告和 stdout 输出。测量用户等待时间时，用单调时钟包围每次进程调用。`spans` 用 `id` 和 `parent` 表示同线程嵌套，用 `dispatch` 关联派发任务的批次。`aggregated` 将同名步骤合并，`incl_ms` 包含子步骤，`self_ms` 扣除直接子区间的并集。不同线程可能重叠，自身耗时占比之和可以超过 100%。

`batches` 记录调度并发度 `jobs`、限制原因 `reason`、从派发到收齐的 `elapsed_ms`、任务覆盖时间 `covered_ms` 和累计任务用时 `task_ms`。例如两个 100 ms 的任务重叠 60 ms，覆盖 140 ms，累计 200 ms。`workers` 进一步分解分轨及修复的 Python 进程用时，包含启动与退出、准备、加载、推理和写出。它们已计入外部进程耗时。

记录是否显式传入 `--work-dir`、分解和 DSP 缓存是否命中，以及 `--jobs` 设置。同卷导出的分轨可以预热分解缓存。QC 重建与 `run --offline` 仍从冻结 PCM 独立计算。

### 新旧版本配对测试

在 macOS 或 Linux 上固定一套已验证的冻结 PCM、定稿场景、监听资源和外部工具。给两份 release 可执行文件指定同一套工具和资源路径，保持性能测试与构建、回归错开。以下脚本按本机实测条件要求 APAC、聚类工具和 MacinDecode 监听资源。

```sh
python3 -B tools/validation/benchmark_delivery.py /path/to/spec.json \
  --baseline /path/to/old/mremix --candidate /path/to/new/mremix \
  --pairs 3 --output "$MREMIX_WORK_DIR/comparison"
```

脚本在新目录中预热一次分解和 DSP 缓存，交替先后顺序测量两版 `compile + qc`，检查构建与 QC 报告的一致性。每次独立 QC 仍包含时间线、峰值、APAC 和聚类回测。每 0.8 秒采样进程树 RSS 之和与目录新增分配空间，短峰值可能遗漏，共享内存可能重复计入。逐轮移除临时音频，保留压缩的报告、探针和 `times.jsonl`。冷启动和编译附带预检的收益应另测。

[M4 Pro 全流程计时](validation/profile.md)记录了原串行版本的 20 条命令。[并发与交付性能复测](validation/performance.md)列出了五组新旧版本的配对结果、资源代价和单独的合并预检对照。

## P1 交付回归

用 `cargo test --release --locked --test pipeline p1_ -- --include-ignored` 运行 P1 测试。复合场景覆盖多段处理、去串音回送、低频分频、空间返回、延尾、分段自动化、归档迁移和离线重放。保留个人监听资源和正式工程不变。完整验收还要验证原有 M0 和 v2 配方。

## 检查渲染过峰与历史兼容性

用 `cargo test --release --locked --test pipeline p0_ -- --include-ignored --nocapture` 单独运行跨模块测试。需要本机四路渲染资源。测试从合成信号实测目标增益，先确认 ADM 各轨单独达标，再检查渲染叠加超峰时的局部衰减、静态衰减及独立 QC 拒绝路径。

`legacy_gain_and_dsp_baseline` 使用旧版非空限幅包络和合成对象链，在 macOS arm64 上核对固定的场景、处理报告、PCM 和 ADM 摘要。发布前还应从原始历史配方逐份执行 `mremix run --offline`，避免只用同一个版本生成和核验配方。M0 需要同目录的旧场景与对应冻结清单。v2 必须在相同数值环境中重建原有字节。每次使用新的临时输出路径，核对 `verified` 和 ADM 哈希后再清理该份重放产物。

## 44.1 kHz 原生制作回归

```sh
cargo test --release --locked -p macinremix-engine delivery
cargo test --release --locked --test pipeline native_ -- --include-ignored
python3 -B -m unittest discover -s .agents/skills/mremix/scripts -q
```

检查 44.1 kHz 输入到冻结、四种分解、连续空间移动、IR 转换、LFE 静音和母带输出的采样率与帧数。`native_44k_full_delivery_and_migration` 需要本机四路渲染资源，测试会移走原始及转换后的临时 IR，从归档还原并验证最终 ADM 和 PCM 摘要。对照 48 kHz 的历史摘要时不要重写基准值。

跨仓库测试使用支持 44.1 kHz 独立后处理的 `dsee-compat`。用原生 44.1 kHz 立体声短片段分别运行 `separate` 和 `stems restore`，核对报告中的模型采样率、`resampler`、帧数和保护频带，再把输出作为同率素材冻结。旧版固件处理路径仍使用原有格式限制。

[本机验证记录](validation/native-44100.md)包含分轨、修复、编码回测和历史重放的结果及限制。

## 仓库提交与信息脱敏规范

向本仓库提交代码、文档、示例、测试夹具、验证记录或提交信息时，必须从首次提交起就保持脱敏，不得“先提交后删除”以免残留于 Git 历史：

- **禁止入库的内容**：
  - 本机绝对路径、系统用户名及个人主目录路径；
  - 个人外置存储卷名与挂载路径（需要提及外置卷约定处仅使用 `/Volumes/<卷名>` 等通用占位写法）；
  - 真实商业曲目名、艺人名、专辑名、原录音特征指标或商业曲目绝对时间戳；
  - 商业或私有第三方分发编码器、专有许可证工具与私人封装流程；
  - 个人真实邮箱、访问凭证、令牌、密钥及个人 HRTF / 监听房间二进制资源；
  - AI 会话链接、会话标识或用于追踪会话的提交尾注。
- **推荐替代写法**：
  - 路径与外部工具位置一律使用环境变量（如 `$MREMIX_WORK_DIR`、`$MREMIX_MODEL_DIR`）或通用占位符（如 `/path/to/...`）；
  - 验证素材与测试夹具一律使用程序生成的合成信号，时间描述仅使用选区内相对时间；
  - 个人环境路径、私有分发封装流程和商业曲目重混工程仅保存在仓库与 Git 历史之外的本机配置、外置工作目录或独立产物中。
- **提交前自检**：执行 `git diff` 并核查提交信息，确认无上述敏感信息残留后再提交。

## 发布前检查

- 在仓库外保存工作源、冻结轨、监听资源、配方和验证产物。`archive` 生成的 ZIP 包含母版、工作源、分轨及引用的 IR，不能作为示例工程直接发布。
- 检查 `git diff --cached` 和提交说明。检查完整历史中的提交身份、凭证、路径与素材信息。可运行 `gitleaks git --redact --log-opts=--all` 辅助检查凭证。
- 发布可执行文件时，使用不含个人信息的构建路径和 Cargo 主目录。检查产物是否内嵌源目录、依赖路径和调试信息。将程序移动到新目录后设置 `MREMIX_TOOLS`，再用 `mremix doctor --json` 核对工具查找结果。
