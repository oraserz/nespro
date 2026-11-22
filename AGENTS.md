# AGENTS.md

面向维护者的开发说明。项目是小米手环 10 Pro（固件 `3.101.043`）上的 Canopus 模块，QuickNES 核心，屏幕手柄，ROM 库与存档。

- 模块 id：`nespro`
- 版本：`0.8.1` / versionCode `142`
- 构建产物：`dist/nespro-0.8.1.canopus`
- 许可证：GPL-2.0-only，第三方边界见 `THIRD-PARTY.md`

**证据边界**：0.8.1 已在真机通过第 8 节全部验收（约 58 fps）。后续改动仍按第 8 节复验；无法在真机验证时，至少保证 `canopus build` 与 `package verify` 通过，不要用“主机上能编译”代替设备结论。

---

## 1. 构建

SDK 不在仓库内。默认路径是 `../canopus`，克隆到同级即可；放在别处再运行 `scripts/setup.sh`：

```bash
git clone https://github.com/AstralSightStudios/canopus.git ../canopus
# 可选：SDK 不在 ../canopus 时
./scripts/setup.sh /path/to/canopus

CANOPUS_ROOT=../canopus ../canopus/target/release/canopus build
CANOPUS_ROOT=../canopus ../canopus/target/release/canopus package --build
CANOPUS_ROOT=../canopus ../canopus/target/release/canopus package verify \
  dist/nespro-0.8.1.canopus
```

工具链：Rust + `thumbv8m.main-none-eabi`、clang/clang++、LLD、LLVM `ar`。快速自检用 `canopus doctor`。

**不要直接 `cargo check`**：`build.rs` 要求恰好一个 target feature。必须时写全：

```bash
cargo check --release --no-default-features \
  --features device,canopus-target-private/target-xiaomi-band-10-pro-3-101-043,canopus-target-generated/target-xiaomi-band-10-pro-3-101-043
```

QuickNES 是 C++，由 `build.rs` 编成 `libquicknes_device.a`；`canopus build` 会从 `OUT_DIR` 链接它。独立构建见 `scripts/quicknes_build.py`。

本版构建记录（2026-11-22，host 侧）：`canopus build` PASS，707 sections、434,208 B resident、0 undefined、0 warning；`package --build` 写出 `dist/nespro-0.8.1.canopus`（537,088 B）；`package verify` OK。sha256：`28f4e6c73b5b390374a539236c913a96070c738c35c8876ee6a040b94127273a`。

---

## 2. 三条硬规则

### 2.1 不要在 `canopus_mod_stop` 里销毁模块

`canopus_mod_stop` 只允许置空指针、释放自己 `alloc` 的内存。不要做 FS 写、不要碰 LVGL、不要 `delete` 页面对象（框架已经删过，再删一次是 double free）。历史后果：退出应用直接空指针 + 系统崩溃。

### 2.2 timer 回调里不做 FS、不分配、不碰 LVGL

Supervisor 的 timer dispatch 是同步的。在 timer 里 `read`（哪怕是小文件）会占住 FS 锁，7–8 秒后 `rtc_watchdog` 复位整机。timer 里只允许：读原子量、算帧、`qnes_run_frame`、`ui.post`。

### 2.3 UI 回调里不能有大栈对象

LVGL 任务栈约 65 KB。`let mut dst = [0u16; 61440]` 会生成一次巨大的栈调整，直接 Usage Fault。凡是 `[T; N]` 且 N 上千，一律用 `Vec`/堆。

---

## 3. 生命周期与页面骨架

### 3.1 043 的页面描述符偏移

`on_resume` 和 `on_pause` 之间还有一个 `on_start`：

| 偏移 | 字段 |
|---|---|
| `+0x54` | `on_foreground_data` |
| `+0x58` | `on_start` |
| `+0x5c` | `on_pause` |
| `+0x60` | `on_stop` |
| `+0x64` | `on_ui_destroy` |
| `+0x68` | `page_system_back_fn` |

改动这张表必须加编译期偏移断言，并和 `firmware_page_descriptor` 逐字段比对。这张表错一位，`on_pause` 会在息屏时释放 LVGL 仍在引用的 framebuffer，表现为恢复后冻结 + UAF 复位。

各回调的边界：

| 回调 | 允许 | 禁止 |
|---|---|---|
| `page_on_create` | 建 content、建首屏、一次阻塞 FS | 建 timer 以外的服务调用 |
| `page_on_resume` | 启表、清帧状态、`ui.post` 重绘 | 写 perf、读 ROM、大块分配 |
| `page_on_pause` / `page_on_stop` | 原子写、`game::release_all()` | LVGL / FS / 分配 |
| `page_on_ui_destroy` | 停表、删自己的对象、`present::detach()`、写一次自动存档 | 大块分配 |
| `canopus_mod_stop` | 置空指针、释放自己 alloc 的 | 任何 FS / LVGL / `game::stop` |

### 3.2 页面骨架

标题和 content 是**兄弟**，都直接挂在固件给的 page root 上：

```text
page root (firmware)
├── title   : lvx_page_title_create     0..56
└── content : lvx_content_create       336x424 @ y=56
```

不要在 root 和标题/content 之间再套整页容器，也不要清掉 `SCROLL_ELASTIC` / `SCROLL_CHAIN` / `GESTURE_BUBBLE`。那会同时废掉列表回弹和系统右滑，并让页面内的自管手势依赖一个会吞按下的子对象。

几何使用常量：`CONTENT_TOP_OFFSET = 56`、`CONTENT_WIDTH = 336`、`CONTENT_HEIGHT = 424`。标题不能放进 content，否则会跟着列表滚走。

### 3.3 事件回调

事件回调里只写请求码（`post`），不碰 LVGL。重建在 `pump` → `ui.post` 的 job 里做，那是唯一能安全删除“正在派发事件的对象”的上下文。回调里直接换页会在返回后访问已清空的上下文。

`lvx_content_create` / `lvx_object_create` 在 043 上是同一个 stock 页面内容类。容器默认不可点击；要接收点击必须 `lvx_object_add_flag(obj, 2)`。**同一时刻可点标志与可滚标志不要都开着**：拖动会被滚动机器抢走并发 `PRESS_LOST`，输入会掉。可点容器显式 `clear_flag(0x10 /* SCROLLABLE */)`。

---

## 4. 已证实的坑

### 4.1 043 没有目录枚举，清单就是库

`opendir` / `readdir` 在这个 target 上是 restricted，服务表里的 `dir_open` 永远是空指针。`fs.opendir()` 恒返回 null，且不报错。

所以 ROM 库只能靠 `roms/index.txt`：

- **清单优先**，目录只作兜底。反过来会让一个“非 null 但空”的句柄挡掉唯一有效来源。
- 每行一个文件名；逐行 `stat` 校验存在与大小；失败的行跳过。
- 大小 0 或 > 1 MiB 的行跳过并记日志。
- 允许 `#` 注释与空行，方便用户手改。
- 清单不存在时写一份带格式说明的模板。
- 空态要分三种：清单读不到 / 清单存在但没有条目 / 有 N 行但文件都不在。
- 每次扫描打一行 `lib: index N lines, M dead, roms K[, no list]`。

ROM 由外部同步器（Astrobox 插件「nespro 同步器」）静态写入 `roms/` 和 `roms/index.txt`；模块不注册 `ctx->connect`，没有接收线程或传输协议。不要为了图方便再把接收端加回来。

### 4.2 Cortex-M33 的 unaligned STRD

QuickNES 用相邻两次 `unaligned_uint32_t` 写像素，clang 会合并成一个 64 位 `strd`。M33 对 64 位访问要求对齐，NES 的 x 可以是奇数 → Usage Fault（`CFSR=0x01000000`），表现是“画面一滚动就重启”。x86 宿主测不出来。

修法是在两条 32 位写之间插编译器屏障，**不能只加 `-mno-unaligned-access`**（实测无效）：

```c
((unaligned_uint32_t*)p)[0].val = v0;
__asm__ __volatile__("" ::: "memory");
((unaligned_uint32_t*)p)[1].val = v1;
```

已修的文件：`vendor/quicknes/Nes_Ppu_Sprites.h`、`Nes_Ppu_Bg.h`、`Nes_Ppu_Impl.cpp`、`Nes_Ppu_Rendering.cpp`。**动这几个文件时屏障必须保留。**

### 4.3 `CANOPUS_MEM_BUDGET` 不是上限

`262144` 只被 `available()` 用来报数，真实分配直通固件堆（数 MB PSRAM）。真正的约束是**单次分配**：固件 `malloc` 失败会 assert，assert 会重启手表。`port/src/runtime.cpp` 的 `MAX_SINGLE_ALLOC = 2 MiB` 是策略值，不是查询结果。ROM 上限 1 MiB 是因为读缓冲与核心副本同时存在，峰值约 2× 文件大小。

### 4.4 显示：LVGL 的 I8 是死路

`LV_COLOR_FORMAT_I8` 交给 LVGL 会冻结：`bin_decoder` 把变量索引图展开成 ARGB8888，并按**源指针**缓存。模块原地改同一个 buffer，拿回来的永远是第一帧。VGLite 自带解码器只处理 I1/I2/I4。

因此走 `LV_EVENT_DRAW_MAIN`：`vg_lite_blit_rect` + `INDEX_8`(103) + 256 项 CLUT + scissor，把 8 位索引缓冲直接交给 GPU。真机约 58 fps、`draw_fail=0`。

附带结论：

- `XRGB8888`(0x11) 有 `memcpy` 快路径；`ARGB8888`(0x10) 是逐像素 mix。
- `PENDING_MAX_TICKS` 是拿 tick 数当时间用，周期一改预算就错；用 `PENDING_MAX_MS`。
- VGLite 入口是 `0x0C18xxxx` 的 flash veneer，Thumb 位必须置 1。`vg_lite_finish` 用 target pack 已导出的 `p67_blur_gpu_finish`，不要重复绑定。
- 这些地址不在 target pack 里，必须列入 `Canopus.toml` 的 `allowed_constants`；模块保留运行时回退，地址失效时退回 LUT → XRGB8888 图像路径。

### 4.5 帧节奏由模拟时钟驱动

一 tick 一帧会让帧率等于 tick 率。必须 `next_due += 16639 µs`，没到点的 tick 零成本，单次最多补 1 帧，停顿 > 500 ms 重新锚定。当前 `pump_period_ms = 1`。

### 4.6 单点触控、命中测试与手势

面板只报一个点。`PRESSED`/`PRESSING` 驱动，`RELEASED`/`PRESS_LOST` 释放。必须处理 `PRESS_LOST`，否则手指从 A 滑到 B 时 A 永远按着。息屏收不到 `RELEASED`，所以 `page_on_pause` 里要 `release_all()`。

**这块固件的子对象会截走按下。** 不要把“父容器会收到子对象的 press”当成前提：

- 游戏画面、箭头、箭头文字、A/B/select/start 的文字，都可能成为事件目标。
- 现在画面、箭头、标签和两块透明手势层各自绑定同一套 handler；按在哪个对象上都能拿到坐标。
- 透明手势层必须创建在它要覆盖的对象之后（z-order 最后），并在 `Canopus.toml` 之外显式清 `SCROLLABLE`。
- 右滑：`EV_PRESSING` 里判定并 arm，`EV_RELEASED` 或 `EV_PRESS_LOST` 时才 `post(R_BACK)`。不要依赖抬手坐标：这块面板在抬手时读到的 indev point 可能已经复位。
- 最后按下的 Y 记在 `LAST_PRESS_Y`。固件 `+104` 回调没有坐标，用它兜底：起手 `y < PAD_Y` → 进工具页；`y >= PAD_Y` → 只消费不导航；超过 1 秒视为过期。
- 同一次滑动的固件回调若在工具页显示后才到，`BACK_SERVED` 会消费掉它，避免刚打开的工具页被立刻关掉。
- 控制区 = `y >= 248`。右滑必须从控制区以外起手；控制区起手右滑不导航，整页不会被带走。左滑什么都不做。
- 方向键 = 十字包围盒 `(4,248)-(224,448)`（含中间空洞）。起手必须在这里；之后按当前点查四个箭头矩形，一次只有一个方向。空洞、2 px 内缝、四角空白、十字与 A/B 之间的空白都不出方向；高亮与实际输入同时切换。
- 诊断日志：`touch: sd/sx/sm/su/SB/RB/rt/pd/px/dk/bp`。右滑应有 `sd → sm → su → SB`；完全没有 `sd` 也没有 `RB` 说明触摸在 LVGL 之前就被固件吃掉。

### 4.7 系统返回手势（`+104`）

- 描述符 `+0x68` 是 `page_system_back_fn(descriptor, payload)`，payload = 固件 event + 4；phase 在 `payload + 8`（u16），043 完成 phase = **0x4A**。
- 返回非 0 = 模块消费，固件不播 page-out；返回 0 = 交给固件播退出动画。
- 只有根页返回 0。子屏返回 1 自己换屏，否则会连页面一起被关掉。
- 回调里不要 `delete` 页面或换屏，只写请求码，交给 `ui.post`。
- 游戏页整条消费：它有自己的右滑与 `LAST_PRESS_Y` 判定。
- 工具页：`BACK_SERVED` 未命中时才 `post(R_BACK)` 回游戏。

### 4.8 原生控件优先

只有游戏页需要自绘（`LV_EVENT_DRAW_MAIN` blit 索引缓冲）。其余屏幕用 stock：

```text
lvx_page_title_create(parent, title, mode, cb, ctx)      mode 0=无返回箭头, 1=有
lvx_list_row_create(parent, primary, secondary, trailing)
lvx_list_row_update(row, ...)                            单行更新，不要重建整屏
lvx_msgbox_create(parent, NULL)
```

- 开关的事件挂在 `lvx_list_row_trailing(row)` 上，等 `VALUE_CHANGED`；挂行上收不到翻动。行体也补一个 `CLICKED`，两条路径 post 同一个请求码。
- `lvx_msgbox_create` 的 `extra` 传 `NULL`。传宿主 page 时，box 被固件自己关掉后模块拿不到通知，`close_dialog` 会握悬空指针再删一次。
- 按钮项是 5 个 word：`callback / text / user_data / visual / reserved`。
- 文本指针必须活到 box 销毁，放 `static`，不要放调用栈。
- 没有标题栏和图标位；信息全放 body。
- 行高按 MiSans `hhea` 1.326 em：24 px 字 → 32 px 行，32 px 字 → 43 px 行。
- **一棵页面树最多 32 个节点**。游戏页约 21 个，库页一页 24 行。

### 4.9 版本号三处同步

管理器拒绝同版本或更旧的包。每次出包必须同时改：

- `Cargo.toml` 的 `version`
- `Canopus.toml` 的 `version` / `version_code`
- `src/lib.rs` 的 `MODULE_VERSION`（有编译期断言）

`BUILD_ID` 与设置页「关于」行也要同步。

### 4.10 写文件必须带 `FS_CREATE`

`CanopusFsObj::open` 的 flags 是 Canopus 位，不是 POSIX：

```text
FS_READ = 0x0001
FS_WRITE = 0x0002
FS_APPEND = 0x0004
FS_CREATE = 0x0008
FS_TRUNC = 0x0010
```

只写 `FS_WRITE` 时，文件不存在会直接 ENOENT。`store::WRITE_CREATE` = `FS_WRITE | FS_CREATE | FS_TRUNC`，然后写满循环、`sync`、`close`。保存存档、写清单、写模板、写图标都走它。

### 4.11 原生 `open` 不认识相对路径

`ctx->fs` 的每个方法都收 `ctx`，服务据此把相对名插到 `/data/canopus/m.<id>/` 下面。固件原生 `open()` 只拿到字符串，按调用任务的 cwd 解析；Supervisor 不 `chdir`，cwd 是 `/`。

规则：**同一个文件不能一半走服务、一半走原生调用。**

- 写：服务 + 相对名（顺带建目录）。
- 读：原生 + 绝对前缀 `store::ROOT`。
- `store::read_vfs()` 自己拼前缀；服务读取只作第二选择。
- 诊断：`lib: root <dir> <vfs|svc|none> e<errno> | NL MD roms K`。`vfs e0` 才是路径正确；`none e2` 是文件真的不在。

### 4.12 应用列表图标

- 任务栏槽位是 96×96；117 是旧 Manager 自己的图标尺寸，不是模块槽位。
- `entry.icon` 只收路径。图标落盘到 `/data/canopus/m.nespro/icon.bin`。
- 编码：LVGL v9 头（`0x19` / cf `0x10` ARGB8888）+ BGRA 像素，36 876 B。
- **不能只比大小**：任何 96×96 ARGB8888 都是 36 876 B。换图要逐字节比较。
- 图标在 `.rodata` 常驻（约 36 KiB），因为 `.canopus` 不带散资源，私有目录在首次写入前不存在。
- 改图后重跑 `package --build`；若 verifier 报 unknown constant，把对应像素补进 `allowed_constants`。

### 4.13 许可证与发布

- 项目整体 GPL-2.0-only；QuickNES 是 GPL-2.0；Teenyicons 图形是 MIT。
- Canopus SDK 是 AGPL-3.0-only + 模块豁免，**不随本仓库分发**。
- 仓库不包含 ROM 或固件镜像。
- 发布前跑：

```bash
canopus build
canopus package --build
canopus package verify dist/nespro-<ver>.canopus
```

---

## 5. 数据与目录

```
/data/canopus/m.nespro/
  icon.bin
  roms/
    index.txt
    *.nes
  saves/
    <game>/
      auto.sav
      1.sav … 5.sav
      quick.sav
```

存档 = 16 字节头（`QNSS` + 版本 + ROM 签名 + 长度）+ QuickNES `save_state` 原始字节。签名是前 4 KiB + 文件大小的 FNV-1a，用来挡“存档串游戏”。加载时三重校验：文件头 → 签名 → 核心 `load_state` 返回值（`-22` = 不是这个卡带的存档）。

配置走 KV：`last_rom`、`latch`、`save_on_exit`。KV 上限 key 32 / value 512。

---

## 6. 代码地图

```
src/lib.rs        注册、生命周期、timer、帧节奏、perf     ~1390 行
src/screens.rs    各屏、工具/槽位子屏、输入与手势          ~2590 行
src/store.rs      FS/KV、ROM 表、清单、存档、图标           ~1330 行
src/game.rs       核心生命周期、按键、锁存                 ~400 行
src/present.rs    INDEX_8 blit 与回退路径                  ~780 行
src/vglite.rs     vg_lite 绑定                            ~290 行
src/nes_frame.rs  帧差与 LUT 回退                          ~290 行
src/qnes_ffi.rs   C ABI 绑定                               ~44 行
port/             QuickNES 的 C 外壳
vendor/quicknes/  上游核心（含移植修改）
```

---

## 7. 推荐改动方式

1. 先读本文件第 2、4 节，确认改动没踩在已知坑上。
2. 涉及固件地址/符号时，优先使用 target pack 已导出的记录；新增裸地址必须有静态分析依据并加入 `allowed_constants`。
3. UI 改动优先用 stock 控件；只有游戏画面需要自绘。
4. 输入改动必须在真机上验证“高亮 = 游戏输入”，并检查左、右、上、下、斜向。
5. 出包前执行完整构建、打包、校验，并更新三处版本号。

---

## 8. 真机验收清单

1. 打开应用不黑屏；主页列表能滚、能回弹。
2. 首次打开后 `roms/index.txt` 是模板；同步器写入 ROM 与清单后，重新进入游戏库出现在列表中。
3. 启动游戏后画面正常，帧率约 58 fps，`disp_fps` 与 `fps` 接近。
4. 按住方向 + 点 A：能边跑边跳（锁存开启时）。
5. 画面右滑 → 暂停并进入工具页；左滑无动作；手柄区起手右滑不导航、不出现切换/退出动画。
6. 工具页六行齐全；继续游戏、快速读档/存档、存档管理、设置、退出游戏可用。
7. 存档：退出游戏后 `saves/<game>/auto.sav` 存在；重进可继续；槽位读写正常。
8. 设置两个开关：点开关和点行体各只翻一次，重进状态保持。
9. 方向键：直接点箭头/箭头文字立即生效；按住 ← 划到 ↑ 时 ← 松开、↑ 按下；空洞、内缝、四角空白、十字与 A/B 之间不出方向；划出十字立即松手。
10. 起手点：在 A/B 两侧或 select/start 下方按下再划进十字 → 不出方向。
11. 存档管理：原生 msgbox 弹出、保存/读取/删除/覆盖路径正确，无崩溃。
12. 图标：列表里是白圆底手柄，`icon.bin` 为 36 876 B。
13. 日志：正常扫描出现 `lib: root ... | NL MD roms K`；清单缺失或文件不存在时能从该行定位。

若第 5、9、10 条不通过，先看 `touch:` 诊断行：

- 完全没有 `sd` 也没有 `RB`：触摸在 LVGL 之前被固件吃掉。
- 有 `sd`/`sm` 但没有 `SB`：位移或方向阈值不满足，看 `su` 的 dx/dy。
- 有 `pd` 但方向没有变化：`point_of` 坐标或 `arrow_at` 的矩形不对。
