# 阶段 6：母带处理、过峰溯源与多轮编译收敛

工程中的位置、曲式与音频仍使用工作源时钟。混音后的对象和 LFE 在母带软削峰前一起转换为 48 kHz，主 ADM 端点按绝对帧位置换算一次。

本阶段将混音完成的场景收敛为合规的 **48 kHz / 24-bit Standard BW64 ADM 母版**。核心目标是：**在四路必测渲染（`triple-balance`、`ear`、`room-binaural`、`saf-binaural`）和单轨严格达标的前提下，把 `-18 LUFS` 至 `-1.0 dBTP` 之间的动态与瞬态目标净空真正用起来，而不是保守留白**。

> **关键理念：`-1.0 dBTP` 是目标，不是消极限制**
> - 在 Atmos `-18 LUFS` 响度体系下，`-1.0 dBTP` 框出了多声道母带最宝贵的瞬态与动态释放空间（实操中常设 `--ceiling` 为 `-1.0` ~ `-1.25` dBTP 以给定点量化或编码留出微小安全边际）。
> - 如果在目标响度下四端最高真峰值只到 `-3.0 dBTP` 甚至更低且限幅 `Max GR = 0 dB`，**这绝不是“余量充足的好现象”，而是白白浪费了 2+ dB 可用响度或动态张力**——通常意味着要么响度定标过于保守（无故压到 `-18.5` 以下），要么上游仍停留在原曲压扁的砖墙动态里、根本没有打开强弱段落反差与瞬态冲击。此时应先提高响度逼近 `-18.0 LUFS`，或回到混音释放段落动态对比与瞬态，让峰值自然接近 `-1.0 dBTP` 目标线。

---

## 1. 母带前清场与基线快照

开始母带前先执行两步检查：

1. **清除所有临时监听状态**：`compile` 拒绝存在临时 `object solo` 或 `object mute` 的场景。
2. **录制母带前时间线快照**（供编译后与 `qc --timeline` 逐段对比动态变化）：

```sh
mremix scene validate mix.json
mremix analyze mix.json --timeline --work-dir "$WORK" -o pre_master_timeline.json
```

> `analyze scene.json --timeline` 会运行一次含主母线 DSP 的 `triple-balance` 测量（尚未施加最终软削峰、母带增益和限幅）。

---

## 2. 主母线联动处理（按需）

主母线处理作用于混音汇合后的全频对象链（不含单声道 LFE 的 M/S 操作）：

```sh
# 联动主母线 EQ（支持 --phase linear 与 --channel-mode mid|side）
mremix master eq mix.json --filter high_shelf --frequency 12000 \
  --gain-db 0.5 --q 0.707 --channel-mode side -o m01.json

# 主母线低频收窄（只收窄 Side、保留 Mid；可加 --phase linear）
mremix dsp bass-mono m01.json --bus master --frequency 100 --mix 0.8 -o m02.json
```

> **主母线 M/S 严格配对规则**：`master eq --channel-mode mid|side|left|right` 仅处理明确成对的通道（`front`、`stereo_pair`、`direct_ambience` 环境声、去相关拓宽对）；单声道对象与拆分子对象会被跳过（可在 DSP 日志中核对 `channels.processed` / `channels.skipped`）。

---

## 3. 4× 过采样预削峰与渲染感知共享限幅

### 为什么首选 `render_aware_tp` + 适度软削峰？
- 旧版 `source_peak` 模式仅看源对象采样峰，无法感知多对象在 7.1.4 或双耳渲染器里同相叠加后的渲染过峰，容易触发大额全局静态衰减。
- **`render_aware_tp` 模式**直接结合四路实测渲染真峰值（4× 过采样），按项目 `--ceiling` 求解精细的共享动态包络，仅在真正过峰处做瞬时回退；配合前置 **4× 过采样软削峰（`--soft-clip-db`）**，可以无痛削平 `front` 中 `< 0.1 ms` 的极窄针尖瞬态，避免它们白白吃掉 2–4 dB 的全局响度空间。

```sh
mremix master limit m02.json \
  --mode render_aware_tp \
  --soft-clip-db 1.5 --clip-threshold-db -2.0 --clip-knee-db 1.0 \
  --lookahead-ms 5 \
  --fast-release-ms 25 --release-ms 160 \
  --max-reduction 2.5 \
  -o m03_limited.json
```

参数调优要点：
- `--soft-clip-db`（0.01–12 dB，`0` 关闭）：在共享增益前仅处理超过 `--clip-threshold-db` 的非线性差值；重新设定 `--soft-clip-db` 会重置默认起点和 1 dB 拐点。普通 `preview` 和 `run --until mix` 保留母带前信号，软削峰只在母带与最终重放生效。
- `--fast-release-ms` / `--release-ms`（0.1–2000 ms，快释 ≤ 慢释）：快释追踪瞬态针尖，慢释平滑持续峰值。
- `--max-reduction`：限制单点最大局部衰减深度（常规推荐 2.0–3.5 dB）；超出额度的剩余缺口会自动转由小幅全局静态衰减补足，防止局部抽吸。

---

## 4. 四路探测与过峰溯源（`--peak-hotspots`）

需要在编译前检查过峰并据此调整混音时，用 `master analyze` 探测目标响度下的预期过峰来源。已定稿且无需中途审阅时，可直接使用下一节的 `compile --probe-report` 同时得到这份报告。

```sh
mremix master analyze m03_limited.json \
  --target -18.05 --ceiling -1.1 --peak-hotspots 12 \
  --hrtf-from macindecode --work-dir "$WORK" -o probe.json --json
```

也可以运行 `master gain` 执行完整候选求解（在 `render_aware_tp` 下同样跑最多四轮 S24 复测，但不落盘交付母版）：

```sh
mremix master gain m03_limited.json \
  --target -18.05 --ceiling -1.1 --peak-hotspots 12 \
  --hrtf-from macindecode --work-dir "$WORK" -o gain_solve.json --json
```

### 如何读懂过峰报告并反推优化？
查看 `measurements.projected_peak_hotspots.paths`（或在编译报告里看 `probe.projected_peak_hotspots.paths`）：
- **看事件集中度**：若全部严重过峰只集中在 1–2 个极窄瞬态事件（如单个鼓击或 `front` 针尖），且 `static_reduction_db` 偏大，优先微调 `--soft-clip-db` / `--max-reduction`，或回到上游对应声部微调该瞬态，而不是盲目忍受整曲被拉低响度。
- **看 `source` 归因**：`source` 给出推定源时间窗及母带前 ±5 ms RMS 排序的对象（仅供参考定位，非渲染贡献百分比）；标记为 `unresolved` 的事件多来自混响/延迟尾声，由静态余量自动收敛。
- **响度计算基准与峰值利用率**：目标响度以两路 7.1.4 扬声器（`triple-balance` / `ear`）中**较响的一路**定标（优先贴近 `-18.0` LUFS，如 `-18.05` LUFS，Atmos 扬声器合规区间为 `[-20, -18]` LUFS），而最差单轨或四路任意渲染峰值共同约束所有通道。若四端最高真峰值仍远低于 `-1.0 dBTP`（空出 > 1.5–2 dB 且 `max_gr_db = 0`），说明动态释放或响度目标还有明显可利用空间，勿轻易满足于偏低峰值。

---

## 5. 规格锁定、编译收敛与母带后试听

### 锁定规格并编译 S24 ADM

```sh
mremix spec validate m03_limited.json -o remix_spec.json
mremix compile remix_spec.json \
  --target -18.05 --ceiling -1.1 --peak-hotspots 12 \
  --hrtf-from macindecode --work-dir "$WORK" \
  -o master.adm.wav --report master.build.json --probe-report master.initial.json
```

> `master.initial.json` 保存本次参数下的初估结果。最终增益、复测轮数和 QC 绑定均使用 `master.build.json`。省略 `--report` 时会自动在同目录生成 `master.adm.build.json`。若在 `compile` 命令行覆盖了 `--target` 或 `--ceiling`，阶段 7 运行 `qc` 时必须传实际构建报告。

### 检查编译收敛报告（`master.build.json`）
可用 [../scripts/qc_summary.py](../scripts/qc_summary.py) 快速查看，重点核对每一轮 `attempts`：
- `gain_db` 与 `static_reduction_db`：是否为了保峰值付出了过大的静态增益让步（若超过 1.5–2 dB，说明上游动态或软削峰仍有优化空间）；
- `max_gr_db`：共享限幅实际吃到的最大局部增益衰减；
- `loudness_delta_lu`：实测最响 7.1.4 扬声器相对 `--target` 的偏差；
- `remaining_excess_db`：必须 ≤ 0（四轮后仍超限退出码为 `1`，不可导出配方）。

### 母带后等响试听（不修改母版）

```sh
# 渲染试听并仅对当次试听副本做等响匹配（注意浮点可能 > 0 dBTP，关注 audition.warnings）
mremix render master.adm.wav --renderer room-binaural \
  --hrtf-from macindecode --match-lufs -18 -o master_listen_room.wav
mremix meter master_listen_room.wav --json

# ADM 没有冻结曲式表。查出 chorus_1 的起止秒数后，对场景和母版使用同一时间区间。
# 此处假设段落从 12 秒到 28 秒，请按 structure.json 中的采样位置除以该文件的 sample_rate 换算。
START=12
END=28
mremix preview m02.json --start "$START" --end "$END" --renderer triple-balance -o pre_chorus.wav
mremix render master.adm.wav --start "$START" --end "$END" --renderer triple-balance -o post_chorus.wav
mremix compare pre_chorus.wav post_chorus.wav --match-lufs -o master_delta.json
```

**阶段 6 退出门禁**：
- `compile` 退出码 `0`，且 `remaining_excess_db <= 0`；
- 最响 7.1.4 扬声器贴近目标响度（通常 `-18.2` ~ `-18.0` LUFS，严格不超 `-18.0` LUFS），单轨与四路严格 ≤ `-1.0` dBTP，且四端最高 `Max TP` **合理接近 `-1.0 dBTP` 目标**（未白白闲置 2+ dB 净空）；
- 7.1.4 多声道自身的 DR 未低于双耳（无动态倒挂），等响 AB 对比确认瞬态冲击、低频紧致度与声场宽度未因母带限幅明显塌陷。
- 注意：`compile` 通过仅代表候选通过（`candidate_passed`），**必须进入阶段 7 执行独立 `qc`** 后方可导出配方与交付。
