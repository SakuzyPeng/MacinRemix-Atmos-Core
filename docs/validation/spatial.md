# 空间线索与对象提取验证

[空间线索与对象提取](../CLI.md#空间线索与对象提取)的回归测试使用代码生成的双声道 PCM。下面的输入、断言与命令均可在本地复现。

## 起音时差

[测试夹具](../../crates/cli/tests/spatial.rs)在 48 kHz 下生成两秒信号。右声道含三次短噪声脉冲，左声道复用相同的波形，延迟 33 个采样并乘以 0.6。这样可以分别验证方向、时差和事件计数。所有时间均相对于合成片段起点。

`reports_on_source_and_stems` 要求原始输入和冻结轨的 `spatial_cues` 一致。两者都应检测出三次起音，每次均为右声道领先，估计时差与设定值的偏差小于一个采样。仅指定 `--spatial-cues` 时应省略事件明细。

## 对象提取、分频与重放

- `extract_edit_and_cache` 在片段内提取一个对象，检查干跑、移位、跟随、静音、独听和删除操作。复用缓存应生成相同的对象采样和报告，改变静态位置只改变位置元数据。
- `original_and_stem_share_one_budget` 分别从原始输入和冻结轨提取不同选区。对每种分解方法都检查两条对象轨的有效区间，并写出和读回 ADM。
- `crossover_respects_selection_fades_and_pre_gain_error` 用两个正弦分量验证选区淡入淡出、低频分路和增益前的重构误差。用于诊断的误差应保持稳定，选区外的对象主路应静音。

在仓库根目录运行以下命令。

```sh
cargo test --release --locked -p macinremix-dsp spatial::
cargo test --release --locked --test spatial
```

## 可选的交付回归

具备 FFmpeg、四路渲染器和监听资源后，可以运行完整测试。

```sh
cargo test --release --locked --test spatial -- --include-ignored
```

`alac_input_preserves_channels_and_clock` 检查 ALAC 输入的声道数与采样率。`spatial_delivery` 分别用原始输入、冻结轨和两者组合制作场景，验证编译、四路独立 QC、配方离线重放的 ADM 字节一致性及归档验包。合成信号能验证时差和路由，实际素材的分离质量还需听辨对象与残差。
