# 阶段 5：DSP 混音、独立 LFE 与空间效果（Aux）

本阶段在已确立 3D 骨架的场景上塑形音色、层次、低频冲击与空间深度，并守住两项实战铁律：**不对 `front` 极窄针尖滥用常规压缩**、**为 15 元素编码聚类预留舒适区**。

---

## 1. DSP 处理链、声道选择与处理后侧链

大多数 `dsp` 节点可通过 `--object ID` 作用于声部，或 `--bus NAME` 作用于编组、`front`、`master`、`lfe`。用 `dsp chain --action list|move|bypass|enable|remove` 管理顺序（索引从 0 起）。所有节点在输出端自动补偿内部算法延迟（`effective_offset_samples == 0`）。

### 常用 DSP 节点速查

```sh
# 1) 静态 EQ：支持 peak/highpass/lowpass/high_shelf/low_shelf/bandpass/notch/allpass/tilt
#    支持 --slope 12|24|48 --family butterworth|lr、--phase linear --taps 8193、--channel-mode mid|side|left|right
mremix dsp eq s04.json --object lead_back_vocals --filter highpass \
  --frequency 70 --slope 24 --phase linear --channel-mode side -o d01.json

# 2) 动态 EQ（SVF 平滑引擎）：down 衰减超阈值，up 提升低阈值
mremix dsp dynamic-eq d01.json --object lead_back_vocals --engine svf \
  --filter peak --frequency 3200 --q 2.0 --direction down \
  --threshold -18 --ratio 3 --max-range-db 4 -o d02.json

# 3) 压缩 / 扩展 + 处理后侧链（post_dsp）：读处理链与增益自动化后的控制信号
mremix dsp compressor d02.json --object six_stem_bass --sidechain drums_kick \
  --sidechain-tap post_dsp --detector rms --knee-db 4 --threshold -18 \
  --ratio 3 --attack-ms 4 --release-ms 80 --lookahead-ms 3 --auto-release --mix 0.7 -o d03.json

# 4) 去齿音（wideband_shelf）与差值试听（--delta-audition 仅监听削掉的部分，不改场景）
mremix dsp deesser d03.json --object lead_back_vocals --mode wideband_shelf \
  --frequency 7500 --q 1.5 --amount 4 -o d04.json
# 本例人声链依次为 EQ、动态 EQ、去齿音，索引从 0 起。已有链先用 dsp chain --action list 核对。
mremix preview d04.json --object lead_back_vocals --delta-audition 2 \
  --renderer triple-balance -o vocal_deess_delta.wav

# 5) 进阶频谱与混音节点：gate / multiband / resonance / debleed / align / bass-mono / harmonic_bass / saturation
mremix dsp resonance d04.json --object lead_back_vocals --channel-mode mid \
  --threshold 9 --sharpness 1 --min-hz 2000 --max-hz 4000 --max-cut-db 4 -o d05.json
mremix dsp debleed d05.json --object lead_back_vocals --sidechain drums_kick \
  --sidechain-tap post_dsp --strength 0.5 --floor-db -24 --return-to-front -o d06.json
mremix dsp saturation d06.json --object drums_snare --topology tape \
  --amount 4 --mix 0.4 --band-low-hz 150 --band-high-hz 12000 --match-level -o d07.json
```

**关键规则与避坑**：
- **M/S 与左右声道选择（`--channel-mode`）**：仅作用于明确成对的 L/R 对象（`front`、`stereo_pair`、`direct_ambience` 的环境声、单声道去相关拓宽对）；单声道对象、拆分子对象与 LFE 拒绝 M/S 或左右选择。核查 `analyze` 中 DSP 日志的 `channels.processed` 与 `channels.skipped`。
- **`post_dsp` 侧链禁环**：侧链可跨组，但不能引用拆分子对象、自己或依赖自身的组；临时 `solo`/`mute` 会保留 `post_dsp` 控制信号，成品静音须用 `automation --off`。
- **切勿用常规压缩硬压 `front` 极窄瞬态**：面对宽度 `< 0.1 ms` 的极窄针尖，0.5 ms 起的压缩器压不住反而会压低整曲 RMS；保持 `front` 零压缩，把针尖交给阶段 6 的母带 4× 软削峰 + `render_aware_tp` 限幅精准处理。

---

## 2. 段落级参数自动化与声部推子

```sh
# 声部增益自动化（支持 --sample / --at / --beat / --bar / --section）
mremix automation d07.json --object lead_back_vocals --bar 2 \
  --gain-db -1.5 --ramp-samples 4800 -o d08.json

# DSP 节点参数段落自动化（--section-only 在段内完成两次余弦过渡并自动复原）
# 将第 1 号 SVF 动态 EQ 的最大衰减从 4 dB 暂调到 2 dB
mremix automation d08.json --object lead_back_vocals --index 1 --parameter max_range_db \
  --value 2.0 --section chorus_1 --section-only --ramp-samples 4800 -o d09.json
```

可自动化参数：`gain_db`、`frequency`、`max_range_db`、`threshold`、`mix`、`bypass`（0/1，平滑切换）。线性相位 EQ 保持固定曲线，仅支持 `bypass` 自动化。控制点不可重叠，段落长度须容纳过渡时间。

---

## 3. 独立 LFE 编排、互补分频与相位对齐

独立 LFE 位于固定 7.1.2 床的第 4 轨（默认 22 Hz 高通、80 Hz LR4 低通、−6 dB trim）。按阶段 0 蓝图选出底鼓重拍、贝斯长音、过渡和留白各一处。若要突出底鼓冲击，先独听底鼓，再从低 **3–6 dB** 的贝斯发送量开始混入。发送增益差不能直接说明两轨的实际贡献，须对照合路前后的起音和持续电平。

```sh
# 1) 用两路并行发送做对照。scene init 可能已建立发送，先核对其他低频来源。
mremix lfe sources d09.json
mremix lfe send d09.json --stem drums_kick --send-db -1 -o l01.json
mremix lfe send l01.json --stem six_stem_bass --send-db -5.5 -o l02.json

# 2) 示例在开头留白，主歌收低，副歌回到基准。按实际段落替换时间和 ID。
mremix lfe automate l02.json --silent --start 0 --end 2 -o l03.json
mremix lfe automate l03.json --section verse_1 --gain-db -6 -o l04.json
mremix lfe automate l04.json --section chorus_1 --gain-db 0 -o l05.json
mremix lfe limit l05.json --ceiling -6 -o l06.json

# 3) 逐段对照低频独听和完整混音，再检查与前场的延时、极性。
mremix lfe analyze l06.json --section chorus_1 --json
mremix lfe solo l06.json --section chorus_1 -o lfe_chorus.wav
mremix lfe align l06.json --band 30,100 --search 480 --json
```

**阶段 5 必检项**

- **底鼓和贝斯**。处理后发送会带入对象推子和组处理。若贝斯受底鼓侧链压缩，合路可能在重拍时变弱、间隙回弹。固定监听增益检查是否削峰填谷。`--pre` 取对象 DSP 前信号，绕过对象自动化、组处理和 LFE duck，只用于普通发送。`lfe duck` 让其他对象的处理后发送避让触发源，已有侧链时先检查是否重复压低。
- **段落与瞬态**。对比主歌、副歌和过渡的起音、衰减及停顿，检查 `lfe automate` 控制点、恢复点和 `--silent` 边界。起音偏软时试听小幅 `dsp transient`，它也会影响底鼓主路。只在编曲需要时加入 `hit`、`glide` 或半频合成，持续低频段可以保留原有动态。
- **分频和相位**。若主路需要让出低频，另试互补分频。新场景下分频点不高于母线低通时（`lfe_crossover_version = 2`），`lr4_complementary` 与 `linear_phase` 的低段不再重复经过母线 LR4 低通（母线低通仅作用于普通发送与合成层）：`lr4_complementary` 在接近母线低通频率时与普通发送同相叠加；但 `linear_phase`（零相位）与普通发送（IIR 母线低通）混用，或分频点显著低于/高于母线低通时仍可能出现相对相移。`lfe align` 检查总线相对前场的对齐，只有 `alignment.reliable` 为真且各段一致时才依据建议调整总线延时或极性。

```sh
# 从同一场景各做一次对照，每次只改变一项
mremix lfe send l02.json --stem six_stem_bass --pre --send-db -5.5 -o bass_pre.json
mremix lfe duck l02.json --stem drums_kick --amount 2 -o kick_duck.json
mremix dsp transient l02.json --object drums_kick --amount 2 --gain-db 0 -o kick_attack.json
mremix lfe crossover l02.json --stem six_stem_bass --frequency 60 \
  --mode linear_phase --send-db -5.5 -o bass_split.json
mremix lfe synth l06.json --stem drums_kick --kind glide --section chorus_1 \
  --frequency 58 --end-hz 34 --duration 0.28 --gain-db -12 -o chorus_glide.json
```

查看场景 `lfe analyze` 顶层的 `warnings`。遇到 `lfe_crossover_near_lowpass` 或 `lfe_crossover_above_lowpass` 时，检查母线在分频点额外衰减了多少。遇到 `lfe_mixed_send_phase` 时，按 `lr4_source` 与 `send_source` 逐对复听。25–80 Hz 的 `sum_delta_db` 为负表示净相消，越负越明显。接近零的相关系数本身不足以支持反相，调整总线极性也不会改变两路发送之间的相位差。

---

## 4. 空间效果（Aux）、聚类友好配置与创作延尾

### 去相关与创作延尾

```sh
# 适度去相关（对 stereo_pair / mid_side_split / direct_ambience 环境声生效；不能直接用于 directional_split）
mremix dsp decorrelate l06.json --object strings_clean --strength 0.35 -o a01.json

# 创作延尾（两秒在 48 kHz 工程用 96000 帧，44.1 kHz 工程用 88200 帧）与曲首/曲尾淡入淡出
mremix scene tail a01.json --tail-padding-samples 96000 --fade-in-ms 2 --fade-out-ms 15 -o a02.json
```

### 混响与延迟（为 15 元素聚类预留舒适区）

- **`aux reverb` 默认使用 8 路 FDN 返回**，容易挤占对象数量与 15 元素空间聚类预算。实战推荐用 `--positions positions_4ch.json` 精简为 **4 路对称 3D（后侧 + 高空）返回**，再用 `cluster_master --budget 15` 对比调整前后的声像保留率。

```json
[
  [-1.0, -0.7, 0.3],
  [ 1.0, -0.7, 0.3],
  [-0.8, -0.5, 0.9],
  [ 0.8, -0.5, 0.9]
]
```

```sh
# 1) 4 路对称 FDN 混响（也支持 --ir room_48k.wav 卷积混响，异率 IR 自动转换并随场景保存，archive 打包实际使用的 IR）
mremix aux reverb a02.json --aux hall --object lead_back_vocals \
  --positions positions_4ch.json --decay-ms 1600 --pre-delay-ms 12 \
  --damping 0.35 --diffusion 0.85 --send-db -12 -o a03.json

# 2) 节拍同步延迟（--division 如 1/8、1/4D，或多抽头 --taps taps.json）
mremix aux delay a03.json --aux echo --object lead_back_vocals \
  --division 1/8 --xyz=0,-1,0.35 --send-db -14 -o a04.json

# 3) 关键避坑：稀疏、贴耳、幽灵人声或断电尾奏段落，务必提前切断湿声发送！
mremix aux automate a04.json --aux hall --object lead_back_vocals \
  --section outro_glitch --off --ramp-samples 4800 -o a05.json
mremix aux automate a05.json --aux echo --object lead_back_vocals \
  --section outro_glitch --off --ramp-samples 2400 -o a06.json
```

> `aux send` 会把来源声道取平均汇入单声道效果输入（反相关左右分量可能相消）。关闭**发送**（`--object`）允许已有尾音自然衰减；关闭**返回**（`--return N`）则直接淡出该路湿声。

### 带效果独听与干湿对比

```sh
mremix preview a06.json --solo lead_back_vocals --renderer triple-balance -o vocal_dry.wav
mremix preview a06.json --solo lead_back_vocals --with-effects --renderer triple-balance -o vocal_wet.wav
mremix preview a06.json --solo hall --renderer triple-balance -o hall_only.wav
mremix compare vocal_dry.wav vocal_wet.wav --match-lufs -o dry_vs_wet.json
```

**阶段 5 退出门禁**：
- `mremix scene validate a06.json` 通过（无侧链环、无重叠自动化、对象总数含 Aux 返回 ≤ 118）；
- 干脆稀疏段与断电尾奏无残留湿声糊化；
- 已逐段对照底鼓瞬态、贝斯侧链、LFE 自动化和留白，分别核对发送源之间及总线与前场之间的相位。
