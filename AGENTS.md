# AGENTS.md

面向维护者的开发说明。项目是小米手环 10 Pro（固件 `3.101.043`）上的 Canopus 模块，QuickNES 核心，屏幕手柄，ROM 库与存档。

- 模块 id：`nespro`
- 版本：`0.9.12` / versionCode `155`
- 构建产物：`dist/nespro-0.9.12.canopus`
- 许可证：GPL-2.0-only，第三方边界见 `THIRD-PARTY.md`

**证据边界**：0.8.1 已在真机通过第 8 节全部验收（约 58 fps）。0.9.x 真机数据：0.9.0 40.4 fps（每 band 都 `vg_lite_finish`），0.9.1 45.6 fps，0.9.2 43.9 fps 且撕裂（不提交，交给 LVGL，面板不等它）。0.9.3 恢复“每 band `flush` + 最后一个 band `finish`”。0.9.4 按设计稿重排横屏控件（方角、黑 20%、无按压回馈）、返回手势回到面板坐标（横屏=上滑）、横屏默认关。0.9.5 把横屏阈值减半（120）并恢复系统返回兜底（起手在控件上的按下不导航），修 0.9.4 横屏“返回无效”。0.9.6 引入独立帧流（`src/frame_flow.rs`）：横屏显示仍约 45 fps，但模拟时钟按 NTSC 满速推进，批内只绘制最后一帧；同时去掉每 band 一次多余的整表 cache 失效。`canopus build` 与 `package verify` 通过，不等于设备结论。0.9.6 真机两组数据：SMB3 开屏双卷轴 46.6 fps 模拟 / 25.9 fps 上屏；以真实游戏为主 56.7 / 31.6，仍比 NTSC 慢约 5 %，单次停顿丢了 216 帧。0.9.7 把追帧上限降到 3、上屏改成固定节拍（默认 2 帧一张）、横屏每个 band 同步 `finish` 修撕裂，并把“保持游戏速度”做成设置开关（默认开；关 = 0.9.5 的“显示多快、游戏多快”）。0.9.8 只动手柄：横屏十字的 ↑←→ 下移 14 px 使四臂间距统一 2 px（A 键同步），全部按键改为 `LV_STYLE_OPA` 整体 10 %，方向键热区外扩 12 px、A/B/select/start 外扩 8 px（画面不变），并新增设置项“隐藏界面”（KV `hide_gui`，默认关）。0.9.9 修 0.9.8 的三处误伤：竖屏按键恢复 0.9.5 的 43 % 底板，横屏只淡底板、白色字/烘焙图恢复不透明（0.9.8 的整体 OPA 把字也压到 10 %），隐藏界面改为“画不出来但仍建、仍可点”，不再拆掉控制器。0.9.10 把横屏白色字从全亮降到 75 %（191/255）：既清楚又不抢画面，底板仍是 10 %、竖屏仍是 43 %。0.9.11 修竖屏坏线：0.9.6 起 `qnes_frame_pixels` 少加了一个 `pitch`（`set_pixels` 的 `host_pixels = base + pitch`），源指针上移一整行；同时把竖屏的紧矩形、无条件 `set_scissor`、blit 前 clean+invalidate 恢复成 0.8.1 序列。0.9.12 加游戏库长按删除（确认弹窗与存档删除同一套 `open_dialog`，删文件 + 重写清单 + 重建表），并把“实验性功能”整组默认关：`keep_speed` 默认从 1 改成 0，横屏保持游戏速度从此需要手动打开，竖屏与横屏默认都是 0.9.5 的“显示多快、游戏多快”。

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

本版构建记录（2026-11-28，host 侧）：`canopus build` PASS，707 sections、452,800 B resident、0 undefined、0 warning；`package --build` 写出 `dist/nespro-0.9.5.canopus`（557,568 B）；`package verify` OK。sha256：`392af2a346fda88290f0e171cc42cb407cba29e3d7de8c70e94d3eb87e6bb6ee`。

0.9.6 构建记录（2026-11-29，host 侧，SDK `--depth 1` 的 main）：`canopus build` PASS，705 sections、439,396 B resident、0 undefined、0 warning；`canopus package` 写出 `dist/nespro-0.9.6.canopus`（544,768 B，versionCode 149）。ELF sha256：`0e365e6243f226b8696664ee94f06a47d9293438a79e783c9d3727ca9c1a86d6`。

0.9.7 构建记录（2026-11-29，host 侧）：`canopus build` PASS，705 sections、440,156 B resident、0 undefined、0 warning；`canopus package` 写出 `dist/nespro-0.9.7.canopus`（versionCode 150）。ELF sha256：`2751ed0265a00e79b5f11d2dedd7efc6680ec472854132acd0d9cec6a5ef3eaa`。

0.9.8 构建记录（2026-11-29，host 侧）：`canopus build` PASS，705 sections、440,704 B resident、0 undefined、0 warning；`canopus package` 写出 `dist/nespro-0.9.8.canopus`（547,328 B，versionCode 151），`package verify` OK。ELF sha256：`3d129d12b85fedc30ec7822fb8d305cd56634cdfed0b7d61b246b292965f5232`。布局为纯坐标改动，无真机手感数据；坐标与热区约束见 4.6.1。

0.9.9 构建记录（2026-11-29，host 侧）：`canopus build` PASS，705 sections、440,852 B resident、0 undefined、0 warning；`canopus package --build` 写出 `dist/nespro-0.9.9.canopus`（547,328 B，versionCode 152），`package verify` OK。ELF sha256：`cc360adb6607eee249c289e6086964e4a9b8883ece5a0b8d810b98d496f4f48c`。包 sha256：`54e903820372ddec4fb776e15a85b45ba5c6ea982b89f1b4bdede496abd078d1`。三条改动都是绘制/构建路径，未碰帧流，横屏帧率数据预期与 0.9.7/0.9.8 持平。

0.9.10 构建记录（2026-11-29，host 侧）：`canopus build` PASS，705 sections、440,864 B resident、0 undefined、0 warning；`canopus package --build` 写出 `dist/nespro-0.9.10.canopus`（547,840 B，versionCode 153），`package verify` OK。ELF sha256：`586bf29bc0bc03cd8499c7fb58090c7fa2657f3709ef9c5a6294f5288f09f06a`。包 sha256：`061b9b1600c8ce6fca0c60b2fdd7da3ba604e9be2f99f4497e81cab54bba6870`。只是把 `LAND_GLYPH_OPA` 从 255 改成 191，未碰帧流与布局。

0.9.11 构建记录（2026-11-29，host 侧）：`canopus build` PASS，705 sections、440,964 B resident、0 undefined、0 warning；`canopus package --build` 写出 `dist/nespro-0.9.11.canopus`（547,840 B，versionCode 154），`package verify` OK。ELF sha256：`f03b8ae0f855cf6aaa50cbe2b19c938cc05e664701b2f5b1a3b9f0dee70a1a1f`。包 sha256：`dabfb25418a9e6bfae1607a43429c556dd35d91ea9d629abfe630364edd5e4be`。修复在 `port/src/qnes.cpp` 与 `src/present.rs` 的竖屏分支，未碰帧流；竖屏恢复到 0.8.1 的绘制序列，横屏路径不变。

0.9.12 构建记录（2026-11-29，host 侧）：`canopus build` PASS，705 sections、441,940 B resident、0 undefined、0 warning；`canopus package --build` 写出 `dist/nespro-0.9.12.canopus`（550,400 B，versionCode 155），`package verify` OK。ELF sha256：`a6b66405f5e32f5c67cdedf85299bfabbbde95df162ea23bf326a28651dd324b`。包 sha256：`5d8f0c303391692a6bebea17539454ab275d9c22b34d552ae4caec064110be6e`。改动在 `src/store.rs`（`delete_rom`、`keep_speed` 默认值）与 `src/screens.rs`（库行长按、删除弹窗、请求码 300/360），未碰帧流。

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

**删除（0.9.12）走 `store::delete_rom`：`fs.remove("roms/<name>")` → `prune_index` 重写清单 → `scan_roms` 重建表。** 文件是权威，清单只是索引：只从清单删一行，下一次扫描仍会按 `stat` 把它找回来；只删文件不重写清单，则清单里留下一条永远 stat 失败的死行（扫描会跳过并计入 `dead`，但用户手看清单会以为还在）。`saves/<game>/` 保留 —— 删 ROM 是“腾空间”，不是“忘掉这个游戏”，同名文件放回来时存档应当还在（`rom_signature` 仍会挡住不同 dump）。若删的正是 `last_rom`，一并把 KV 清空，否则首页“继续上次”会指向一个不存在的文件。重建后**所有下标失效**：`SELECTED` 清 0xFF，`LIB_PAGE` 夹到新的末页，否则删掉末页最后一条会停在空列表上。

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

0.9.x 起画面横屏：同一个 `vg_lite_blit_rect` 的 3×3 矩阵同时做 90° 旋转和 1.4 倍缩放（`present::PICTURE_SCALE` = 336/240，点采样）。转过的画面是 336×358，居中放在 336×480 的游戏页里，上下各 61 px 是页面黑底：等比缩放保证像素是方的，黑边是“留”出来的。旋转和缩放都发生在 GPU 采样时，CPU 仍然不碰像素。`present::TURN_CW` 一个常量就能翻转旋转方向。横屏控件按设计稿浮在画面上（`screens::LAND_*`）；image 回退模式在 CPU 上按同一几何旋转缩放，只有 GPU 路径失效时才会走到。

**横屏每个 band 的 `draw_main` 末尾 `vg_lite_finish`（0.9.7 起）；竖屏沿用 0.8.1：非末 band `vg_lite_flush`，最后一个 band 才 `finish`。** 0.9.0 每 band 都 finish（40 fps）；0.9.2 完全不提交、交给 LVGL（43.9 fps，画面撕裂）——面板 flush 不会等模块的命令。0.9.3 的组合是实测不撕裂的版本：band 内异步提交，最后一行所在的 band 等一次。竖屏 1:1、画面小，异步提交等得到；横屏 1.4× 旋转、每 band 约 2 ms GPU 时间，必须每 band 同步等待，否则面板会读到没画完的行。竖屏也每 band 等待只是把 GPU 与 LVGL 串行化，比 0.8.1 慢。`last` 必须用未 clamp 的 `oy + obj_h` 判断，clamp 到 band 高度会让每个 band 都以为自己是最后一段。scissor 只在画面确实小于本 band 的 clip 时才重设（`narrower`），否则原样还给 LVGL。回读自检按“尝试次数”递减 `CHECKS_LEFT`，不能按成功次数：选不到采样点时它会让最后一个 band 永远 finish。

竖屏/横屏两套几何都在 `present`：竖屏是 256×240、1:1、纯平移（矩阵要减去 source rect 原点）；横屏是 336×358、90° + 1.4×（矩阵按 `PICTURE_SCALE`）。`attach(image, landscape)` 设置当前模式，`build_game` 负责按同一开关建画面和控件。回退的 image 模式也按模式转/缩放，FB 一次按大尺寸分配、描述符按当前模式重建。

0.9.1 真机：`fps=45.6`，`emu_x100=984`、`pub_wait_x100=1014`（LVGL 上一帧刷屏把 publish 挡了 10 ms）、`draw_x100=228`，即一帧 ≈ 模拟 9.8 + 刷屏 10.1 + publish 0.4。`draw_px/frame=120,288`（336×358）。按这张 GPU ≈26 Mpix/s 的采样填充率，这张图本身就要 ~4.6 ms；0.8.1 的 58 fps 是 61 k 像素、1:1、不旋转的复制快路径。所以“满屏放大 + 旋转”与 58 fps 在单线程帧结构里不可兼得：要么接受 ~46 fps，要么缩小画面/放弃旋转。0.9.2 的 `blit_x100` / `wait_x100` 用来确认剩下 2.3 ms/band 是在 `vg_lite_blit_rect` 里面还是在提交里面。

附带结论：

- `XRGB8888`(0x11) 有 `memcpy` 快路径；`ARGB8888`(0x10) 是逐像素 mix。
- `PENDING_MAX_TICKS` 是拿 tick 数当时间用，周期一改预算就错；用 `PENDING_MAX_MS`。
- VGLite 入口是 `0x0C18xxxx` 的 flash veneer，Thumb 位必须置 1。`vg_lite_finish` 用 target pack 已导出的 `p67_blur_gpu_finish`，不要重复绑定。
- 这些地址不在 target pack 里，必须列入 `Canopus.toml` 的 `allowed_constants`；模块保留运行时回退，地址失效时退回 LUT → XRGB8888 图像路径。
- **绘制前只需要 `cache_clean`，不需要 invalidate —— 但只对横屏成立。** 原来 `cache_flush_invalidate(clean + invalidate)` 在 blit 前执行，blit 后又 invalidate 一次，前一次在横屏上是纯浪费：invalidate 的作用是让 CPU 读到 GPU 的像素，绘制前那块区域马上要被 GPU 覆盖，没有 CPU 读者；更贵的是它走固件的整表 D-cache 失效（`0x1FE0` 字节），横屏画面跨多个 band 时等于每个 band 都把 QuickNES 的 12 KB 工作集踢出一次。0.9.6 只在横屏保留了 clean-only；**竖屏 0.9.11 起恢复 0.8.1 的 clean + invalidate**，与紧矩形、每 band 无条件 `set_scissor` 一起，让竖屏绘制序列逐行等价于原版（见下一条的真正根因）。竖屏是 1:1 平移，源矩形外扩 1 texel 只会画到 band 外；`set_scissor` 是全局驱动状态，跳过设置会继承上一 band / 上一 pass 的矩形，一旦那个矩形更小，顶部几行就被裁掉 —— 所以竖屏宁可每 band 多一次 invalidate，正确性优先。
- `qnes_frame_pixels()` 不能直接返回 `frame().pixels`：`emulate_skip_frame` 期间 `host_pixels` 是 NULL，该字段退化成 `0 + left`，是一个非法地址。桥接层改为返回模块自己的缓冲，但**起点不是分配基址**：`Nes_Emu::set_pixels` 存的是 `host_pixels = base + pitch`（第一行 stride 是 scratch），`emulate_frame` 再加 `frame_t::top * pitch`（`top` 恒 0）和 `frame_t::left`。正确地址是 **`base + pitch + left`**，不是 `base + left`。0.9.6–0.9.10 少了这一个 `pitch`，源指针上移整整一行：竖屏顶部出现一条 scratch 行（用户报的“画面上方有坏线”），画面整体上移 1 px、底部少 1 px。`kRows = 242` 就是为这一行 scratch 留的（`272 × 242`，可见区只用到 241 行）。

### 4.5 两级节拍：模拟时钟与上屏节拍，可开关

一 tick 一帧会让帧率等于 tick 率，所以 0.9.5 及以前“显示多少帧、游戏就跑多少帧”：横屏 45 fps 时 NES 只有 75 % 速度。0.9.6 起由 `src/frame_flow.rs` 拆成两个独立问题：**该模拟几帧**、**什么时候值得画一张**。

| 常量 | 值 | 作用 |
| --- | --- | --- |
| `FRAME_PERIOD_US` | 16 639 | NTSC 精确周期 `1e6 × 29780 / 1789773`，不是 16 667 |
| `MAX_CATCHUP_FRAMES` | 3 | 单次回调最多推进 3 帧（≈28 ms）；0.9.6 的 5 帧（46 ms）是抖动来源 |
| `PUBLISH_MIN_FRAMES` | 2 | 默认 2 帧一张图：模拟 60 fps、上屏约 30 fps |
| `PUBLISH_MAX_FRAMES` | 3 | 设备跟不上时放宽到 3 帧一张（20 fps 上屏） |
| `STRAIN_LIMIT` | 4 | 连续 4 张图都欠帧，才认定“设备是瓶颈”并放宽节拍 |
| `STALL_RESET_US` | 500 000 | 超过即视为暂停/息屏，重锚定而不是追帧 |

每个 tick：算出 `late = now - next_due`（i32 回绕比较），`late < 0` 零成本返回；`due_frames = late / 16639 + 1`，`steps = min(due_frames, 3)`；`late > 500 ms` 只跑 1 帧并重锚定。**先问 `PUBLISH_GATE.peek(steps)`**：这一批会凑满一张图时，批尾那帧才 `render=1`，否则整批不绘制。`present::begin_frame()` 推迟到那一帧之前，让不可见帧与上一张图的 GPU 排空重叠。`commit()` 只累加真正成功的帧，中途出错下一 tick 从原地重试。`PublishGate::commit(ran, deferred)` 决定是否 `prepare` + `ui.post`；`deferred > 0` 连续 4 张图就把节拍放宽一档（只升不降，`reset()` 回到 2 帧，避免周期性速度摆动）。

- 批内只有最后一帧绘制并上屏，前面的帧用 `emulate_skip_frame` 推进 CPU/PPU/APU 和输入。跳帧不改模拟状态、不碰像素缓冲，已由 300 帧对照测试逐字节验证（存档、调色板、整幅画面一致）。
- 普通积压**不丢弃**：没补完的帧留在 `next_due` 里，下一 tick 继续。只有 `plan.stalled`（> 500 ms）才把停顿时间计入 `stall_drop`。
- 暂停、息屏恢复、切横竖屏 → `FRAME_FLOW.reset()` + `PUBLISH_GATE.reset()`，只跑 1 帧，不回放暂停时间。

**0.9.7 起这是设置项“保持游戏速度”（KV `keep_speed`，位于“实验性功能 → 横屏显示”下面）；0.9.12 起默认关 —— 实验性功能整组默认关，这一项会改变手感（画面重复帧而不是游戏变慢），不该替用户默认打开。** 默认关时横屏就是 0.9.5 的“显示多快、游戏多快”（约 25–45 fps 游戏速度），想满速要在设置里手动打开。 关掉即回到 0.9.5 行为：`FrameFlow::set_keep_speed(false)` 让 `plan()` 每次只给 1 帧并把 `first_due_us` 设成 `now`（`commit` 因此永远重锚定，不积压），`PublishGate::set_enabled(false)` 让每帧都上屏、`every()` 报 1。`set_keep_speed(on, landscape)` 的第二个参数只在横屏为真：竖屏每帧上屏本来就装得下（约 58 fps），再按 2 帧一张会平白砍半到 29 fps。两个 setter 都会 `reset()`，所以中途切换不会回放上一模式的积压。`perf.txt` 的 `keep_speed=1/0` 就是当前模式；`disp_every` 在关闭时恒为 1。

**产品默认值只在 `store`，不要在调度器里再放一份。** `FrameFlow::new()` / `PublishGate::new()` 的初值仍是“开”，那是供单元测试直接构造的中性基线；实际模式由 `build_game` 在建页后、第一帧之前用 `set_keep_speed(store::keep_speed(c), landscape)` 覆盖。两处各说各话时最先坏的是竖屏（每帧上屏被砍半）。读 `perf.txt`：`keep_speed=1` 时 `fps` 跟 `target_fps` 走、`disp_fps = 60 / disp_every`，`render_skip ≈ frames - published`；`keep_speed=0` 时两者相等。`disp_every` 已是 3 而 `fps` 仍明显低于 60，瓶颈在模拟 CPU，看 `emu_x100`。

不要再用“补一帧 + 追不上就重置”的写法：那等于把掉帧转成慢动作，而且重置会静默丢掉积压时间。

**上屏前的缓存写回只在“有消费者”时做。** `present::prepare` 是一次整段 D-cache clean（65,280 字节）。它只在两种情况下需要：本帧确实要 `ui.post`，或者已有一张 pending 帧的回调马上要读这块缓冲。没有消费者的帧（被 `PUBLISH_MIN_MS` 挡下、或 pending 未超时又不会再发）直接跳过，省掉一次硬件 clean。**不能反过来省**：pending 回调读的是同一块缓冲，批内最后一帧覆盖它之后仍必须 `prepare`，否则回调画的是旧像素。

### 4.6 单点触控、命中测试与手势

面板只报一个点。`PRESSED`/`PRESSING` 驱动，`RELEASED`/`PRESS_LOST` 释放。必须处理 `PRESS_LOST`，否则手指从 A 滑到 B 时 A 永远按着。息屏收不到 `RELEASED`，所以 `page_on_pause` 里要 `release_all()`。

**这块固件的子对象会截走按下。** 不要把“父容器会收到子对象的 press”当成前提：

- 游戏画面、箭头、箭头文字、A/B/select/start 的文字，都可能成为事件目标。
- 现在画面、箭头、标签和两块透明手势层各自绑定同一套 handler；按在哪个对象上都能拿到坐标。
- 透明手势层必须创建在它要覆盖的对象之后（z-order 最后），并在 `Canopus.toml` 之外显式清 `SCROLLABLE`。
- 右滑：`EV_PRESSING` 里判定并 arm，`EV_RELEASED` 或 `EV_PRESS_LOST` 时才 `post(R_BACK)`。不要依赖抬手坐标：这块面板在抬手时读到的 indev point 可能已经复位。
- 最后按下的 Y 记在 `LAST_PRESS_Y`。固件 `+104` 回调没有坐标，用它兜底：起手 `y < PAD_Y` → 进工具页；`y >= PAD_Y` → 只消费不导航；超过 1 秒视为过期。
- 同一次滑动的固件回调若在工具页显示后才到，`BACK_SERVED` 会消费掉它，避免刚打开的工具页被立刻关掉。
- 控制区 = `pad_top()`：竖屏是 `PAD_Y` = 248；横屏控件浮在画面上，`pad_top()` = 480，整页都是手势面。右滑必须从控制区以外起手；控制区起手右滑不导航，整页不会被带走。左滑什么都不做。
- 横屏的控件在“握持帧”（480×336）里定义，经 `land_rect` / `land_point` 映射回面板：面板 `(x, y)` 对应握持帧 `(y, W - x)`。设计稿（FigCraft `document.json`）：方向键 68/80 px 方块在握持帧左侧（`LAND_ARROWS`：上 56,72 / 下 56,224 / 左 0,142 / 右 100,142 —— 0.9.8 把 ↑←→ 下移 14 px，四臂统一相距 2 px），A/B 80×80 在右侧贴边（400,72 / 400,198，A 与 ↑ 上边齐平），select/start 144×26 竖条在底部（85,308 / 251,308）；全部**方角**、底板 10 %（`LAND_KEY_OPA` = 26，走 `BG_OPA`）、白色字与烘焙图 **75 %**（`LAND_GLYPH_OPA` = 191，走 `TEXT_OPA` / 图片对象 OPA），**无按压回馈**（横屏下 `paint_key` / `rect_bg` 直接跳过）。箭头字形选的是面板坐标系里转过来才对的方向（游戏上 = “→”、左 = “↑”、右 = “↓”、下 = “←”）。A/B/select/start 的文字用 `assets/land_labels.bin`（`scripts/land_labels.py` 生成）的旋转位图：A/B 32 px（标题字号）、select/start 24 px（设计稿字号），固件没有可用的文字旋转 API。
- 返回手势始终用**面板坐标**（和竖屏一样）：横屏握持时它就是向上的滑动。横屏阈值 `LAND_SWIPE_MIN_DX` = 120（面板宽度的 36 %），`LAND_SWIPE_MAX_DY` = 60。固件系统返回仍然是兜底路径：`request_back` 在 `LAST_PRESS_PAD == 0`（起手不在任何按键上）且按下未过期时 `post(R_BACK)`；横屏没有 `PAD_Y` 分界线，所以必须用这个标志，否则按在 A/B/十字上的边缘滑动也会退出。横屏开关默认关（KV `landscape` 缺省 0）。
- 方向键 = 十字包围盒 `(4,248)-(224,448)`（含中间空洞）。起手必须在这里；之后按当前点查四个箭头矩形，一次只有一个方向。空洞、2 px 内缝、四角空白、十字与 A/B 之间的空白都不出方向；高亮与实际输入同时切换。
- 诊断日志：`touch: sd/sx/sm/su/SB/RB/rt/pd/px/dk/bp`。右滑应有 `sd → sm → su → SB`；完全没有 `sd` 也没有 `RB` 说明触摸在 LVGL 之前就被固件吃掉。

### 4.6.1 横屏手柄的热区与隐藏

**热区与绘制分离，改判定不要改坐标表。** 方向键的可点范围是 `LAND_ARROWS` 各矩形外扩 `LAND_HIT_PAD` = 12 px，`arrow_at` 取“到最近矩形的切比雪夫距离 ≤ 12”的那个箭头；`stick_surface` 的透明层和 `in_dpad` 也按同一外扩量创建，否则外圈按压会漏到下面的页面手势层。十字四角距离所有矩形都超过 12 px，仍然不出方向，这是原设计，不要为了“整块都能按”改成象限判定。

A/B/select/start 的面是 `lv_image`，无法靠坐标表判定；`pad_button_image` 在创建可见按钮**之前**先建一个外扩 `LAND_KEY_HIT_PAD` = 8 px 的透明容器，绑定同一套 `pad_press` / `pad_release` 和同一个 `PAD_KEYS` 下标。z-order 决定先命中按钮、再命中外圈；两者发的是同一个键。8 px 是上限：A/B 之间只有 46 px，再宽两个键的热区会相接。

`LAND_DPAD_V0` 必须跟随 ↑ 的上边：0.9.8 十字下移 14 px 时它同步从 58 改成 72，否则包围盒顶部多出 14 px 既不按键、又吃掉页面手势的死区。`rect_bg`（竖屏按下换色）必须走 `key_plate_opa()`，否则按下瞬间从 43 % 跳到 100 %。

**按键透明度分两层：底板用 `BG_OPA`（29 / 0x1D），字形用 `TEXT_OPA`（89）或整体 OPA（95 / 0x5F）。不要按公开 LVGL 编号推断整体 OPA。** 这张私有属性表里 `BG_OPA = 29 (0x1D)`、`BORDER_OPA = 50`、`TEXT_OPA = 89` 与 LVGL 9 公开枚举一致，但整体 `LV_STYLE_OPA` 是 **95**，不是公开的 `0x016`。依据 `canopus/targets/xiaomi-band-10-pro-3.101.043/evidence/EVID-UI-1043-OPACITY-001.json`：`.043` 的 opacity wrapper（runtime `0x002be9f4`）载入 `0x5f` 并调用同一个 style dispatcher，渲染器 `sub_2BAA9C` 把属性 95 乘进 layer 不透明度。属性 95 作用于对象和子对象，一个值同时淡背景、文字和烘焙图；`BG_OPA` 只淡背景，字仍是全亮。0.9.8 把 10 % 设在整体 OPA 上，结果连白字一起压到 10 %，在黑色画面上等于看不见 —— 0.9.9 改回分层：横屏底板 `BG_OPA = 26`（10 %）、字形 `TEXT_OPA = 191` 或图片对象整体 OPA `191`（0.9.10 起 75 %）；竖屏底板 `BG_OPA = 110`（0.9.5 原值，43 %），字形 255。**不要对一个同时含底板和字的对象设整体 OPA 来求“半透明按键”**，那一定会把字一起淡掉。

**隐藏界面（`hide_gui`）只把透明度置 0，不拆控件。** 0.9.8 在 `build_game` 里提前 `return`，隐藏后方向键与 A/B 根本没进对象树，用户拿到的是一张不能玩的画面。0.9.9 起 `GUI_HIDDEN` 只影响绘制：`key_plate_opa()` / `key_glyph_opa()` 返回 0，`pad_button` / `pad_button_image` / `rect_bg` 照常建对象、挂 `FLAG_CLICKABLE` 和 `pad_press` / `pad_release` / `stick_*`，竖屏的黑色 `pad` 容器在隐藏时改用 `bg = None`（否则会留一条黑带）。因此隐藏后按键位置、热区、方向判定与显示时完全一致，只是画不出来。不要改成 `lv_obj_add_flag(HIDDEN)`：那会把对象从命中测试里摘掉，等于 0.9.8 的老问题。

### 4.7 系统返回手势（`+104`）

- 描述符 `+0x68` 是 `page_system_back_fn(descriptor, payload)`，payload = 固件 event + 4；phase 在 `payload + 8`（u16），043 完成 phase = **0x4A**。
- 返回非 0 = 模块消费，固件不播 page-out；返回 0 = 交给固件播退出动画。
- 只有根页返回 0。子屏返回 1 自己换屏，否则会连页面一起被关掉。
- 回调里不要 `delete` 页面或换屏，只写请求码，交给 `ui.post`。
- 游戏页整条消费：它有自己的右滑；兜底路径只在起手不在按键上（`LAST_PRESS_PAD == 0`）时 `post(R_BACK)`。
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
- 同一行既要“点”又要“长按”时用 `row_menu(parent, prev, primary, secondary, trailing, tap, hold)`：两条事件各 post 自己的请求码。长按先到，抬手时 LVGL 仍会补一个 `CLICKED`，`on_row_hold` 置 `LONG_FIRED`、`on_row_click` 第一条就是把它换掉并返回；漏了这一步会“长按弹出删除、松手又进了游戏”。`show()` 里会复位 `LONG_FIRED`，所以换页之后不会吞掉下一次点击。游戏库的长按删除就是这种用法（0.9.12）。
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
src/lib.rs        注册、生命周期、timer、发布、perf         ~1390 行
src/frame_flow.rs 帧流：应补帧数、有界追帧、上屏节拍、开关   ~546 行
src/screens.rs    各屏、工具/槽位子屏、输入与手势          ~3098 行
src/store.rs      FS/KV、ROM 表、清单、存档、图标           ~1355 行
src/game.rs       核心生命周期、按键、锁存                 ~400 行
src/present.rs    横竖屏矩阵、INDEX_8 blit 与回退路径       ~1120 行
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
8. 设置三个开关（连点、自动保存、保持游戏速度）：点开关和点行体各只翻一次，重进状态保持。
9. 方向键：直接点箭头/箭头文字立即生效；按住 ← 划到 ↑ 时 ← 松开、↑ 按下；空洞、内缝、四角空白、十字与 A/B 之间不出方向；划出十字立即松手。
10. 起手点：在 A/B 两侧或 select/start 下方按下再划进十字 → 不出方向。
11. 存档管理：原生 msgbox 弹出、保存/读取/删除/覆盖路径正确，无崩溃。
12. 图标：列表里是白圆底手柄，`icon.bin` 为 36 876 B。
13. 日志：正常扫描出现 `lib: root ... | NL MD roms K`；清单缺失或文件不存在时能从该行定位。
14. 库内删除（0.9.12）：长按一行 → 只弹出确认框，松手不启动游戏；点“删除”后该行消失、`roms/` 与 `index.txt` 都不再有它；删的若是当前最后一页唯一一条，回到库页应停在前一页而不是空白；删掉 `last_rom` 后主页“继续上次”不指向空文件。
15. 设置默认值（0.9.12）：清掉 KV（或全新安装）后，“实验性功能”三行——横屏显示、保持游戏速度、隐藏界面——都是关。

0.9.3 起设置页有“实验性功能 → 横屏显示”（0.9.4 起默认关，KV `landscape`）。0.9.7 起它下面多一行“保持游戏速度”（KV `keep_speed`；0.9.12 起默认关）：开 = 上屏约 30 fps、NES 按 60.10 fps 运行；关 = 0.9.5 的“显示多快、游戏多快”。0.9.8 起再下面一行“隐藏界面”（KV `hide_gui`，默认关）：开 = 画面照常，手柄的底板与字形透明度置 0（横屏仍是 10 % 底板、75 % 字的几何），按键、热区、方向判定全部保留，可盲按操作，右滑仍进工具页。开：画面横屏（顶边在面板右侧），336×358、上下约 61 px 黑边；控件按设计稿：方向键方块在左、A/B 在右、select/start 在底，黑底板 10 %、白色字 75 %、方角、按下无变化；右滑仍按面板坐标，横屏时表现为上滑，要划过 120 px 才进工具页；起手在按键上的滑动不走系统返回兜底。关：0.8.1 的竖屏布局（256×240 画面 + 黑底手柄），右滑 96 px。若横屏出现半帧/撕裂，说明提交-等待组合回退了，按 4.4 恢复 `flush` + 最后 band `finish`。帧率限制（数字选择器）未做：target pack 没有 spinbox/roller/slider 绑定，只有 `bar` 进度条。

0.9.7 起横屏验收：`perf.txt` 里 `keep_speed=1`、`disp_every=2` 时，`fps` 应接近 `target_fps`（60.1）、`disp_fps` 约 30；`catchup_n` 持续增长、`render_skip` 约等于 `frames - published`。两种模式对照：`keep_speed=0` 时 `disp_every=1`、`fps` 与 `disp_fps` 相等（横屏约 45），这就是 0.9.5 的慢速行为。若 `keep_speed=1` 但 `fps` 明显低于 60 且 `disp_every` 已是 3，瓶颈在模拟 CPU 或总功耗，看 `emu_x100` 与 `slice_x100`。

若第 5、9、10 条不通过，先看 `touch:` 诊断行：

- 完全没有 `sd` 也没有 `RB`：触摸在 LVGL 之前被固件吃掉。
- 有 `sd`/`sm` 但没有 `SB`：位移或方向阈值不满足，看 `su` 的 dx/dy。
- 有 `pd` 但方向没有变化：`point_of` 坐标或 `arrow_at` 的矩形不对。
