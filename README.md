<p align="center">
  <img src="assets/icon-512.png" width="128" alt="nespro icon">
</p>

# nespro

先说在前面：我没有 Rust/C 基础，这个项目完全由 DeepSeek 编写，问题可能不少。所以，我不建议你以肉体之躯通读代码。

小米手环 10 Pro（固件 `3.101.043`）上的 NES 模拟器，以 [Canopus](https://github.com/AstralSightStudios/canopus) 模块形式运行。模拟核心为 QuickNES；模块提供 ROM 库、存档槽位和屏幕手柄。

## 功能

- QuickNES 核心，真机约 58 fps；画面 256×240，居中显示。
- ROM 库：读取 `roms/index.txt`；打开或重新进入游戏库时自动扫描，空库页提供「重新扫描」。长按任意游戏行可删除该 ROM（先弹确认框，与删除存档同一套弹窗）；只删文件、不动 `saves/` 里的存档。
- 存档：自动存档、快速存档、5 个编号槽位；工具页内可直接读写。
- ROM 同步：通过 Astrobox 插件「nespro 同步器」把 ROM 和 `index.txt` 直接写入模块私有目录，不依赖原生应用端。
- 屏幕手柄：方向键、A/B、select/start；方向键按当前触摸的箭头命中，支持按住换向。横屏底板 10 %、白色字 75 %（竖屏保持 0.9.5 的 43 % 底板与全亮字），热区比画面外扩一圈；设置里可整体隐藏手柄，隐藏后仍可盲按操作。

## 环境要求

- 一块小米手环 10 Pro，固件 `3.101.043`。
- 已安装 Canopus Manager。
- 自行准备合法拥有的 NES ROM（本仓库不包含任何 ROM）。

## 安装

1. 从 Astrobox 获取安装包。
2. 在 Canopus Manager 中安装并启用模块。

> 管理器会拒绝同版本或更旧的包；覆盖安装前请确认版本号。

## 游戏库格式

首次打开应用会创建私有目录，并写入一份带格式说明的 `roms/index.txt` 模板：

```
/data/canopus/m.nespro/roms/
  index.txt
  *.nes
```

`index.txt` 每行一个文件名，支持 `#` 注释和空行；只有清单里的文件才会出现在库中，单个 ROM 上限 1 MiB。「nespro 同步器」会把 ROM 和清单一起同步到该目录；手动放文件时，需要自己把文件名加进 `index.txt`。

同步后重新进入游戏库即可刷新列表；空库页也可以点「重新扫描」。

删除：长按游戏行 → 确认「删除」。模块会删掉 `roms/<name>.nes`，重写 `index.txt`（去掉已不存在的条目）并立即重建列表，不需要手动重新扫描。存档目录 `saves/<游戏名>/` 会保留，同名 ROM 放回来仍能读到原来的档。

## 操作

### 游戏页

| 操作 | 行为 |
|---|---|
| 画面区右滑 | 暂停游戏，进入工具页 |
| 画面区左滑 | 无动作 |
| 手柄区起手右滑 | 无动作，整页不会被带走 |
| 方向键 | 起手在十字区域内（含中间空洞）；手指当前在哪个箭头就按哪个；一次只有一个方向 |
| A / B / select / start | 按下生效，抬起释放 |

方向键的起手区域是十字包围盒 `(4,248)-(224,448)`。中间空洞、四角缝隙以及十字与 A/B 之间的空白都不会产生方向；从这些位置划到某个箭头时，以当前箭头为准。高亮与实际发送给游戏的按键一致。

横屏手柄画在游戏画面之上，坐标随 90° 旋转：十字四臂间距 2 px，A 键与 ↑ 上边齐平；横屏底板以 10 % 不透明度绘制，白色字与 A/B 烘焙字为 75 %；竖屏保持 0.9.5 的 43 % 底板与全亮字。热区比画面各外扩一圈（方向键 12 px、A/B/select/start 8 px），因此画面大小不变、可点范围更大。设置 → 实验性功能里的「隐藏界面」把底板和字全部透明化，但按键、热区和方向判定照常保留——画面干净，仍可盲按出招，右滑仍可进入工具页。

### 工具页

工具页提供：继续游戏、快速读档、快速存档、存档管理、设置、退出游戏。设置里的开关会立即写入 KV；从设置返回工具页时，游戏保持暂停。「实验性功能」整组默认关：横屏显示、保持游戏速度、隐藏界面都需要手动打开；关着时就是 0.9.5 的行为（竖屏、显示多快游戏多快、手柄可见）。

### 存档

```
/data/canopus/m.nespro/saves/<game>/
  auto.sav      # 自动存档
  quick.sav     # 快速存档
  1.sav … 5.sav
```

存档包含 ROM 签名，换游戏读取会被拒绝。文件系统不记录修改时间时，存档管理页只显示大小，这是预期降级。

## 构建

Canopus SDK 不在本仓库内。把 Canopus 克隆到本仓库的同级目录即可（`Cargo.toml` 默认使用 `../canopus`）；如果放在别处，运行 `scripts/setup.sh` 改写路径：

```bash
git clone https://github.com/AstralSightStudios/canopus.git ../canopus
# 可选：SDK 不在 ../canopus 时
./scripts/setup.sh /path/to/canopus
```

工具链要求：Rust + `thumbv8m.main-none-eabi`、clang/clang++、LLD、LLVM `ar`。如果 `../canopus/target/release/canopus` 还不存在，先在 SDK 中构建：

```bash
cd ../canopus
cargo build --release -p canopus-cli
```

构建、打包并校验：

```bash
CANOPUS_ROOT=../canopus ../canopus/target/release/canopus build

CANOPUS_ROOT=../canopus ../canopus/target/release/canopus package --build
CANOPUS_ROOT=../canopus ../canopus/target/release/canopus package verify \
  dist/nespro-<version>.canopus
```

把 `<version>` 换成 `Canopus.toml` 里的版本号。

修改 `assets/icon-96.png` 后重新生成图标：

```bash
python3 scripts/launcher_icon.py assets/icon-96.png assets/launcher_icon.bin
```

开发约束、已验证的坑和真机验收清单见 [AGENTS.md](AGENTS.md)。

## 项目结构

```
assets/            应用列表图标（SVG / PNG / LVGL .bin）
port/              QuickNES 的 C 外壳与 freestanding 头文件
scripts/           构建、图标编码与开发脚本
src/               Rust 模块：页面、存储、存档、显示、输入
vendor/quicknes/   上游 QuickNES 核心（含少量移植修改）
Canopus.toml       模块清单、target、verifier 允许常量
Cargo.toml         Rust 包与 SDK 路径依赖
```

## 设计说明

- **显示**：QuickNES 输出索引帧；`LV_EVENT_DRAW_MAIN` 里用 `vg_lite_blit_rect` 把 `INDEX_8` + CLUT 直接交给 GPU。LVGL 的 I8 解码器会按源指针缓存，原地改写同一缓冲只会得到第一帧，因此不能走 LVGL 解码。
- **输入**：这块固件的子对象会截走按下事件，所以画面、箭头、标签和两块透明手势层都各自绑定 handler；右滑在移动中判定，抬手或 press-lost 时换页，并用最后一次按下的 Y 给固件系统返回回调兜底。
- **ROM 库**：043 没有目录枚举，`roms/index.txt` 就是库；同步器负责把文件名写进清单。
- **暂停**：游戏页的返回不直接退出游戏，而是暂停进工具页；退出是工具页里的显式一行。
- **横屏手柄**：`LAND_ARROWS` 是绘制与命中共用的唯一坐标表；热区由 `LAND_HIT_PAD` 外扩，`arrow_at` 按最近的箭头判定。A/B/select/start 用一块透明命中框外扩 8 px，可见面不变。横屏底板走 `BG_OPA = 26`（10 %），字走 `TEXT_OPA = 191`（75 %）、烘焙图走对象 OPA 191；竖屏底板 `BG_OPA = 110`（0.9.5 原值）。
- **帧源指针**：`qnes_frame_pixels()` 返回的是 `base + pitch + left`，不是 `base + left` —— `Nes_Emu::set_pixels` 里 `host_pixels = base + pitch`（首行 stride 是 scratch），`emulate_frame` 再加 `top`（恒 0）与 `left`（8）。少加一个 `pitch` 会让画面整体上移一行、顶部露出 scratch 行（0.9.6–0.9.10 的竖屏坏线）。跳帧时 `frame().pixels` 退化成 `0 + 8`，所以桥接层必须自己算这个地址。
- **帧节奏**：模拟时钟驱动，不使用 tick 率；每帧 16.639 ms。横屏低帧率时有界追帧（单次最多 3 帧），批内只绘制并上屏最后一帧，保证 20–60 fps 显示范围内游戏仍按 NTSC 原速运行；超过 500 ms 的停顿和暂停恢复会重新锚定，不回放暂停时间。横屏上屏另有固定节拍（默认 2 帧一张，约 30 fps；竖屏不受影响，仍每帧上屏），设置里的“保持游戏速度”控制整套补偿，0.9.12 起默认关（= “显示多快、游戏多快”），打开后按 NTSC 原速运行。

## 许可证

本项目以 **GPL-2.0-only** 发布，完整文本见 [LICENSE](LICENSE)。

第三方组件与许可证边界见 [THIRD-PARTY.md](THIRD-PARTY.md)，包括：

- QuickNES Core：GPL-2.0（`vendor/quicknes/`）
- Teenyicons：MIT（应用列表图标）
- Canopus：AGPL-3.0-only + 模块豁免（构建依赖，不随仓库分发）

仓库不包含 ROM、固件镜像或 Canopus SDK 文件。请只使用合法来源的 ROM。
