# 阶段 4：3D 空间编排、防硬中置坍缩与 360° 轨迹

空间网格固定为 512 个工程帧。`orbit_trajectory.py` 从 `--input-scene` 读取工程采样率，独立生成时可传 `--sample-rate 44100`。一秒内最大斜坡在 44.1 kHz 为 86 格，在 48 kHz 为 93 格。

空间编排决定了作品是「宽立体声搬家」还是「真正的三维全景声」。本阶段核心守住三条铁律：**健康的 3D 能量分工**、**防硬中置（C）坍缩**、**360° 轨迹密集细分**。

---

## 1. 初始化场景与 3D 能量分工原则

```sh
mremix scene init frozen/stems_manifest.json --method multichannel_wiener -o s00_init.json
mremix inspect s00_init.json
```

- **不要退回全静态前场**：若全部对象堆在 `Y ≈ 0.9–1.0` 的 `stereo_pair`，前方 `L+R+C` 会占 80%+ 能量、侧后仅 10%、天空仅 5%，毫无沉浸感。
- **健康的 3D 能量分工**：
  - **底盘稳前场**：贝斯、底鼓、前方残差 `front`、主干节奏伴奏守住宽幅 L/R 虚拟中置，稳固原曲冲击力与焦点；
  - **配器与环境进中后场和天空**：弦乐、和声/人声环境声、吊镲、高空打击乐、节拍延迟大胆推向侧后（`Y < 0`）与高度层（`Z ∈ [0.4, 0.9]`），目标是让前后比从 >16 拉开到约 8–11、天空能量占比达到 **6%–10%**。

---

## 2. 物理中置锚定、防硬中置坍缩与拓扑决策树

### 厘清边界：防硬中置坍缩 ≠ 清空中置 `C`
- **硬中置坍缩针对的是「本身存在左右声像分布的元素」**：如双录吉他、宽幅分解和弦、带左右瞬态的鼓组或宽立体声铺底。原曲靠 L/R 形成宽阔声像，若误用 `directional_mono` 将其压成单声道灌进物理 `C`（`X ≈ 0, Y = 1, Z = 0`），才会吸干原本的左右声像、导致声音死锁在眉心正中。
- **舞台中央的实体乐器/主唱必须锚定物理 `C`**：如果编曲在正前方本就存在明确的中央主体（例如单声道主唱直达声、室内乐/协奏曲正中的大三角钢琴主音、明确居中独奏点声源），在多声道 Atmos 中**必须用物理中置 `C` 稳固结像**（例如让核心主体落在物理中置、音板/琴体反射或两翼配器向 `±X` 宽幅展开）。
- **严禁物理中置空洞（`C% ≈ 0%`）**：切勿为了迎合 2.0 折混的 `side_retention` 指标或教条式害怕 `C%` 高，就把中央实体乐器机械推到硬左右 `±1.0` 使 `C` 声道接近数字静音。耳机双耳预览很难暴露正中空洞，但放到真实 7.1.4 扬声器房间里，听者稍微偏离皇帝位中央乐器就会发虚漂移；**存在中央乐器却把 `C` 放成 `0%`，属于不合格交付**。

### 多声道解耦与动态松弛
不要把整首高密度曲目只拆成两三对常满载的 `stereo_pair` 堆死在 `L/R/Ls/Rs` 主扬声器里——那样每个声道仍在扛原曲压缩砖墙，不仅声场拥挤，还会导致 7.1.4 多声道动态（DR）反而低于双耳。应尽可能将不同演奏声部、直达主体与环境/反射解耦到独立席位，并结合乐句强弱与呼吸做段落动态与克制的微动，让扬声器随编曲真实轮换松弛。

### 拓扑选择决策树（不要盲信 `eligible: true`）

先对冻结分轨跑分析，再按声部性质选择拓扑：

```sh
mremix stems analyze frozen --stem <ID> --json
```

| 声部特征 | 推荐拓扑 | 原因与注意事项 |
| --- | --- | --- |
| 存在宽幅左右声像的主干（分解和弦木吉他、双录吉他、带左右瞬态的军鼓、宽幅扩宽/强混响轨、立体声贝斯/底鼓） | **`stereo_pair`**（默认） | 保留原始左右声像与宽幅虚拟中置，防止被压单声道引发硬中置坍缩 |
| 舞台正中的明确单声道主体（主唱直达声、居中大三角钢琴主音、明确居中点声源） | **`center_mid`**、**`direct_ambience`** 或独立单声道锚点 + 侧翼/音板配对 | **必须在物理 `C` 建立实体锚定**（`direct_ambience` 占 3 轨，直达锚定正中、环境声推侧后/高空），同时保持两翼宽阔，不吞噬左右声像 |
| 单一居中或移动的点声源、且左右高度同相、无宽幅左右声像待保留 | **`directional_mono`** | 先 `--dry-run` 查看 `metrics.directional_mono` 的局部 ILD 分布与斜坡数；未提取部分回到 `front` |
| 同一轨含多个明确方向声像（如高频大跨度踩镲/打击乐群） | **`directional_split`** | 41 声像桶最多拆 1–3 个子对象（`<id>:1`, `<id>:2`, `<id>:3`），各占 1 轨，残差回 `front` |
| 只需要剥离局部选区内的左右跳动元素或带可靠 ITD 时差的敲击/拨弦 | **`object extract` + `--select`** | **优先用 `--select` 显式跳过 `X ≈ 0` 的居中候选**，只提取偏离中线或带可靠时差的独立事件 |
| 需要独立控制中央与两侧宽度 | **`mid_side_split`** | 拆出 Mid 与 ±Side，可对 Side 做去相关或推侧后 |

> **关键坑提示**：对 `directional_mono` / `directional_split` 对象执行 `object set --xyz` 或 `object move` 会自动将 `source_pan.follow` 置为 `false`（CLI 会提示 `source_pan_follow_disabled`），提取仍按原轨迹，输出改为手动轨迹。需要恢复自动追踪时可对 `object extract` 子对象传 `object set --follow`，或对无手动移动的 `directional_mono` 重执行 `object split --topology directional_mono`。

---

## 3. 局部空间线索分析与 `object extract`

无需分轨模型也可直接从原曲（省略 `--stem`）或已加入场景的分轨（`--stem ID`）选区提取 1–3 个对象：

```sh
# 示例时间从输入文件起点计算，请按实际敲击位置调整选区。
# 1) 查看选区起音时差（right_lead_ms）、电平差（right_minus_left_db）与频带相干
mremix stems analyze frozen --stem other --spatial-events --start 0.2 --end 0.85 --json

# 2) 先 --dry-run 看候选编号。下例假设有三个候选，跳过中间的第二个。
mremix object extract s00.json --stem other --object fx --start 0.2 --end 0.85 --dry-run
mremix object extract s00.json --stem other --object fx --start 0.2 --end 0.85 --select 1,3 -o s01.json

# 3) 调提取强度/门限、重定位与低频路由
mremix object set s01.json --object fx:1 --strength 0.85 --confidence 0.45 --bass-route full -o s02.json
# --bass-route 可选：inherit（默认，~90Hz 以下留原路）/ full / crossover（--frequency 20..120 --send-db）/ send（默认 -6dB）
```

验证扣除效果时，务必同时跑 `--solo fx:1` 和 `--mute fx:1` 预览（独听含其专属 LFE，可加 `--mute lfe` 单听主路），并检查 `mremix analyze s02.json --json` 中的 `processing.spatial`。

---

## 4. 手画 360° 绕头轨迹规范（两条硬坑与解法）

### 硬坑 1：严禁单块 >1 s 的长斜坡
用 4 个外墙角点配 1–5 秒长斜坡时，部分渲染器（如 `mradm` 的 `triple-balance`）会在块起点直接跳到目标角点冻住，导致渲染输出丢失平滑绕圈听感。
- **硬性解法**：手画长距离或 360° 轨迹时，**按 512 帧网格细分，每步各轴坐标变化默认 ≤ 0.05**。半径 1 的正方形外墙一圈长 8，至少要 160 步；2.4 秒一圈时通常每步为 1–2 个网格（约 11–21 ms）。

### 硬坑 2：绕圈角速度过慢会“几乎看不出/听不出”
每圈 7.5–21 秒时位移感极弱。想让听感与视图都明确感知绕头运动：
- 周期控制在 **1–2 小节（约 1.5–3.5 秒一圈）**；
- 选择**中高频清晰、与主奏有音色反差的单声道点对象**（如干脆的节拍回声、幽灵人声、高频合成器脉冲、独立打击乐）。

### 几何合法性与跨零铁律（与引擎 `clear()` 校验完全一致）
1. **听者禁区**：所有点必须满足 `x, y ∈ [-1, 1]`、`z ∈ [0, 1]` 且 `max(|x|, |y|, z) >= 0.6`，并且相邻两点线段全程不得穿入 `(-0.6, 0.6)^3` 内部。顺逆时针切换时必须沿当前外墙衔接，绝不能对角横穿原点。
2. **512 帧网格**：空间移动起点自动对齐到最近的 512 帧网格，相邻移动不得时间重叠。
3. **跨 `X = 0` 授权**：
   - `object move` 还会校验原始声像与目标的左右关系。脚本生成对象绕圈时显式传入 `--allow-lr-flip`，即使路线经过 `x = 0` 也能让偏侧声部绕到对侧；
   - **`aux move` 不支持 `--allow-lr-flip`**，因此 `aux` 闭环绕圈必须显式经过 `x = 0` 的正前 `(0, 1, z)` 与正后 `(0, -1, z)` 节点，确保每一步都满足 `a.x * b.x >= 0`。

### 使用内置脚本自动生成与校验轨迹

不要手算几十个关键帧，直接调用 [../scripts/orbit_trajectory.py](../scripts/orbit_trajectory.py)：

```sh
# 1) 已有场景内的单声道对象，2.4 秒一圈，顺时针沿八边形绕两圈
python3 scripts/orbit_trajectory.py \
  --mode object --object synth_arp \
  --start-sec 64.0 --period-sec 2.4 --turns 2 \
  --z 0.35 --shape octagon --direction cw \
  --input-scene s03.json --output-scene s04.json --emit-shell > orbit.sh && sh orbit.sh

# 2) 仅预览 Aux 环线的几何和时间，自动插入 x=0 过前/后点
python3 scripts/orbit_trajectory.py \
  --mode aux --aux echo --return-index 1 \
  --start-sec 96.0 --period-sec 2.0 --turns 1 \
  --z 0.45 --shape circle-wall --direction ccw --emit-json
```

- `--emit-json` 只校验环线自身。用 `--validate-json 文件` 复查相邻点衔接、禁区、步长和网格。
- `--emit-shell` 在第 0 帧单独设置初始位置，首条斜坡从第 512 帧开始，终点按指定时间对齐。若从中途起转，生成脚本时须提供实际输入场景。脚本先用 `mremix analyze --dry-run` 查询位置，再于起转前补入接近起点的移动，必要时沿 `Z=0.6` 绕过禁区。预留接入时间，场景改动后重新生成命令。
- `--ramp-frames-512` 限定单步最多占用的网格数。若 `--max-step` 与周期冲突，生成失败并提示所需步数。半径 1、1.5 秒一圈时可选择 `--shape circle-wall`，或者延长外墙绕圈周期。

---

## 5. 编排校验与局部预览

```sh
mremix scene validate s04.json
mremix preview s04.json --section chorus_1 --renderer room-binaural \
  --hrtf-from macindecode --work-dir "$WORK" -o preview_chorus.wav
# 临时检查单轨或残差（不修改场景文件）
mremix preview s04.json --solo front --renderer triple-balance --work-dir "$WORK" -o preview_front.wav
```

> 预览生成的浮点 WAV 没有自动峰值保护，试听前可先用 `mremix meter` 核对电平或加 `--match-lufs -18` 仅调整当次试听响度。
