<div align="center">

<img src="assets/logo/fastpin.png" width="120" alt="FastPin Logo">

# FastPin

**常驻托盘的 Windows 截图工具**

标注编辑 · 本地 OCR · API / 划词翻译 · 长截图 · 贴图钉住

</div>

## 关于

**本项目完全由 vibe coding（AI 辅助编程）完成。**

实现上参考了两个优秀的开源项目：

- **[snow-shot](https://github.com/mg-chao/snow-shot)**（GPL-3.0-or-later）—— 图像拼接、UI 元素检测、贴图、切图等模块直接来自它，或按它的实现移植
- **Zshot** —— FastPin 最初基于它二次开发而来

在参考项目的基础上，FastPin 新增的功能是标注工具里的**云线**。

## 功能

- **区域截图**：冻结帧框选，窗口 / 元素自动吸附，可自定义选区边框（实线 / 虚线、粗细、颜色）
- **标注编辑**：矩形 / 椭圆、箭头（直线 / 曲线，可选左 / 右 / 两端 / 无箭头与实心 / 空心 / 横杠头部）、画笔、荧光笔、马赛克、聚光灯、橡皮擦、序号（默认 20px，大小可在设置中调整），支持撤销 / 重做；矩形、椭圆、箭头、画笔、马赛克可旋转（按住 `Shift` 吸附 15°）
- **文字与气泡**：多行编辑（光标移动、选择、复制 / 剪切 / 粘贴）、字号 / 加粗 / 对齐 / 颜色 / 描边，可加矩形 / 椭圆 / 圆角菱形边框；对话气泡（矩形 / 椭圆 / 圆角菱形 / 思考云）支持多条尾巴，样式默认值存进配置
- **本地 OCR**：PP-OCRv6 本地推理，截图不上传；识别窗口内可编辑表格结果
- **翻译**：可用你自己配置的 OpenAI 兼容 API（密钥存 Windows 凭据管理器）或本地翻译模型；选中任意程序的文字后按 `Ctrl` + `Alt` + `T` 即可划词翻译，译文浮窗可选中文字复制
- **二维码 / 条码识别**
- **长截图**：自动滚动 + 特征匹配拼接，可切图、拼图、导出 PDF
- **贴图钉住**：无边框置顶、拼接成组、组内标注（工具同截图编辑）；文本贴图自动换行且文字可阅读 / 选择，图片贴图直接查看，文件 / 文件夹显示信息卡片
- **截图历史**：缩略图浏览、筛选、删除
- **自动更新**：从 GitHub Releases 检查并下载，安装前校验 SHA-256
- **托盘常驻**：无主窗口，设置独立打开

## 快速上手

装好后程序静默进托盘，直接按热键：

| 热键 | 动作 |
| --- | --- |
| `Ctrl` + `Alt` + `A` | 区域截图 |
| `Ctrl` + `Alt` + `W` | 区域截图，只进剪贴板 |
| `PrtSc` | 全屏截图 |
| `Ctrl` + `Alt` + `R` | 录屏（再按一次停止） |
| `Ctrl` + `Alt` + `T` | 划词翻译 |
| `Ctrl` + `Alt` + `P` | 贴图剪贴板内容 |
| `Ctrl` + `Alt` + `Shift` + `P` | 万能贴图（贴图选中内容） |

热键可在「设置 → 快捷键」里重新录制。托盘左键单击 = 区域截图，右键菜单里有设置和退出。

万能贴图：在其它应用里选中文本、图片、文件或文件夹后按 `Ctrl` + `Alt` + `Shift` + `P`，程序会复制选中内容并创建贴图——文本自动换行且可拖选复制，图片直接显示，文件 / 文件夹显示为信息卡片；`Ctrl` + `Alt` + `P` 则直接对当前剪贴板内容贴图。

划词翻译：选中任意程序里的文字后按 `Ctrl` + `Alt` + `T`，译文字样在鼠标旁的浮窗里显示；浮窗内文字可拖动选中后用 `Ctrl` + `C` 复制选中片段，未选中时 `Ctrl` + `C` 复制整段译文，`Esc` 关闭。

框选后覆盖层不关闭，可直接在选区上标注 / 取字 / 翻译 / 长截图，`Enter` 或「完成」结束。

## 从源码构建

需要 Rust 1.100.0（MSVC，`rust-toolchain.toml` 已固定版本，rustup 会自动安装）和 Windows 10/11 SDK。OCR 模型已随仓库提供（`models/ocr/`），无需联网下载。

```bash
cargo build --release                              # 产出 target/release/FastPin.exe
cargo test --workspace
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
```

设置存 `%LOCALAPPDATA%\FastPin\settings.json`。

## 许可证

GPL-3.0-or-later，见 [LICENSE](LICENSE) 与 [NOTICE](NOTICE)。

FastPin 包含来自 snow-shot（GPL-3.0-or-later）的代码并参考其实现，因此整体按 GPL-3.0-or-later 发布。
