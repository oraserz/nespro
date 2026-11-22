# 第三方组件与许可证

本项目整体以 **GNU General Public License v2.0 only（GPL-2.0-only）** 发布，
完整文本见根目录 [`LICENSE`](LICENSE)。版权所有 (C) 2026 0nd9ama。

下面列出仓库中包含或构建时依赖的第三方作品。发布二进制包时请一并保留本文件。

## QuickNES Core

- 位置：`vendor/quicknes/`
- 许可证：**GPL-2.0**（上游 `LICENSE` 原文见 `vendor/quicknes/LICENSE`）
- 版权：QuickNES 原作者及 libretro/QuickNES_Core 贡献者
- 说明：以上游源码为基础，包含少量移植修改（mapper 诊断钩子、Cortex-M33
  非对齐访问屏障），详见 `vendor/quicknes/UPSTREAM.md`。修改同样以 GPL-2.0
  发布。

## Teenyicons

- 位置：`assets/icon.svg` 中的 NES 手柄图形
- 许可证：**MIT**
- 版权：(c) 2020 Anja van Staden
- 上游：https://github.com/teenyicons/teenyicons（revision `6dbf86f`）
- 说明：图标只改了颜色、缩放和线宽；图形本身来自上游。MIT 允许在保留
  版权与许可声明的前提下使用、修改和再分发。

## Canopus

- 位置：构建依赖（`Cargo.toml` 中的 `../canopus/sdk/rust/*`），不随本仓库分发
- 许可证：**AGPL-3.0-only**，并附带模块豁免
- 上游：https://github.com/AstralSightStudios/canopus
- 说明：Canopus 的模块豁免允许由 `canopus build` 构建的模块（以及包含模块的
  `.canopus` 包）以任意条款分发；`sdk/`、`runtime/`、`templates/` 等文件本身
  仍为 AGPL-3.0。本仓库不复制这些文件，使用时需自行获取 Canopus。

## 固件接口地址

`src/vglite.rs`、`src/screens.rs` 和 `Canopus.toml` 中包含少量 043 固件的
函数入口/veneer 地址。这些地址是通过对该固件做静态分析得到的接口事实，不包含
第三方源代码；模块在运行时通过 Canopus Supervisor 加载，不包含或再分发固件本身。

## ROM 文件

本仓库不包含任何 NES ROM。请只使用你合法拥有的卡带转储或明确允许再分发的
homebrew ROM。
