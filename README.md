<p align="center">
  <img src="icon/mxrun-128.png" width="76" alt="MxRun">
</p>

<h1 align="center">MxRun</h1>

<p align="center"><strong>打开软件，就像打出一个词。</strong><br>用输入法的节奏打开目标：热键随手呼出，拼音首字母联想候选，按数字选行启动——手不用离开键盘。</p>

<p align="center">Windows 键盘启动器：输入拼音开应用，按 <code>@</code> 找文件，按 <code>=</code> 做计算。</p>

<p align="center">
  <a href="https://github.com/mon6912640/MxRun/releases/latest"><img alt="最新版本" src="https://img.shields.io/github/v/release/mon6912640/MxRun?label=release&amp;color=2563eb"></a>
  <a href="https://github.com/mon6912640/MxRun/releases"><img alt="累计下载量" src="https://img.shields.io/github/downloads/mon6912640/MxRun/total?color=16835b"></a>
  <img alt="Windows x64" src="https://img.shields.io/badge/Windows-x64-0078d4">
  <a href="LICENSE"><img alt="MIT License" src="https://img.shields.io/badge/license-MIT-555"></a>
</p>

<p align="center">
  <strong><a href="https://mon6912640.github.io/MxRun/">项目官网</a></strong>　·　<strong><a href="https://github.com/mon6912640/MxRun/releases/latest">下载 Windows 便携版</a></strong>　·　<a href="docs/使用指南.md">使用指南</a>　·　<a href="https://github.com/mon6912640/MxRun/releases">更新日志</a>
</p>

<p align="center">
  <img src="docs/images/launcher.png" width="680" alt="MxRun 主界面，搜索框右侧是文件搜索和计算器入口，下方是带编号的常用应用">
</p>

## 第一次使用

1. 在[最新发布页](https://github.com/mon6912640/MxRun/releases/latest)下载文件名以 `-portable.zip` 结尾的压缩包，解压到固定目录，运行 `mxrun.exe`。
2. 按 **`Alt+F1`** 呼出搜索框，输入 `jsj`，选中「计算器」，按 `Enter` 打开。
3. 再次呼出时，如果想用的应用已经排在第 2 行，直接按 `2` 就能启动。

MxRun 会自动查找开始菜单中的应用和已安装的商店应用，并根据启动次数和最近使用时间调整排序。刚装好的应用还没出现？按 `F5` 扫描一次。

## 为什么像输入法？

MxRun 的手感参照输入法设计：打开目标不再是“找图标 → 点鼠标”，而是“切出来 → 敲首字母 → 选候选”。

| 输入法体验 | MxRun 的对应体验 |
| --- | --- |
| 随手切出输入框，用完即走 | 按热键呼出（默认 `Alt+F1`），执行后自动收起，Esc 或失焦即隐 |
| 敲首字母，候选词马上联想 | 输入拼音首字母、全拼或自定义关键字，候选边打边出 |
| 按数字选词上屏 | 空框直接按 `1-8` 启动对应行；打字时若结果不变（或为空）也可直接按数字选行 |
| 个人词频、自定义短语 | 常用项越排越靠前，支持专属触发关键字与参数输入历史 |

按数字若改变了匹配结果会照常继续搜索；想不受条件限制地精确选行，输入 `#` 加序号即可（如 `b#3` 执行第 3 行）。内置「快捷键速查」一屏看全所有按键。

## 一个搜索框，三种用法

| 用途 | 输入示例 | 操作 |
| --- | --- | --- |
| 应用 | `记事本`、`jishiben` 或 `jsb` | 按 `Enter` 启动，也可以双击结果 |
| 文件 | `@设计` | 按 `Enter` 打开，或按 `Ctrl+Enter` 定位到所在目录 |
| 计算 | `=128*36` | 输入时直接显示 `4608` |

**文件搜索需要本地索引。** 可以运行 [Everything](https://www.voidtools.com/zh-cn/downloads/) 并安装命令行工具 `es.exe`，也可以运行 [anything](https://github.com/mon6912640/anything/releases/latest)，使用随附的 `ae.exe`。在「设置 → 文件搜索」中检测工具或指定路径。[查看配置步骤](docs/使用指南.md#配置文件搜索)

## 管理常用快捷项

点击主界面右上角的 `?` 打开「快捷键速查」，四宫格打开「快捷项管理」，齿轮打开「设置」。速查入口也可以从设置侧边栏或托盘右键菜单进入。

- **给应用设置短关键词。** 选中一项按 `F2`，例如把「文件资源管理器」的关键词改成 `expl`。也可以按 `Insert`，把常用目录、网址或命令加到列表里。
- **应用升级后打不开？** MxRun 会尝试从原开始菜单快捷方式找回新路径。匹配成功后，保留原关键词和启动记录。也可以按 `F5` 扫描，再到「快捷项管理 → 失效」查看剩余快捷项或重新指定路径。
- **从资源管理器添加。** 在设置中开启右键菜单或「发送到」入口，就能直接把选中的文件或目录加入 MxRun。

## 界面预览

截图为真机界面（使用演示数据）。界面可跟随系统主题，也可以固定为浅色或深色。点击图片可查看大图。

<table>
  <tr><th>文件搜索</th><th>常规设置与快捷项管理</th></tr>
  <tr>
    <td width="46%" valign="top"><a href="docs/images/files.png"><img src="docs/images/files.png" alt="@ 模式文件搜索，按序号列出匹配的文件和文件夹"></a></td>
    <td width="54%" valign="top"><a href="docs/images/settings.png"><img src="docs/images/settings.png" alt="浅色主题的常规设置，可修改呼出热键、开机自启和自动发现"></a><br><br><a href="docs/images/manager.png"><img src="docs/images/manager.png" alt="深色主题的快捷项管理，可按来源、失效状态和最近删除筛选"></a></td>
  </tr>
  <tr><th colspan="2">快捷键速查（右上角 ? 图标、设置侧边栏或托盘菜单一键直达）</th></tr>
  <tr><td colspan="2" align="center"><a href="docs/images/shortcuts.png"><img src="docs/images/shortcuts.png" width="800" alt="内置快捷键速查页，四组卡片列出常用按键与作用"></a></td></tr>
</table>

## 常用快捷键

| 按键 | 作用 |
| --- | --- |
| `Alt+F1` | 呼出或隐藏 MxRun，默认热键可更改 |
| `↑` / `↓` | 切换选中项 |
| `Enter` / 空格 | 在应用列表中启动选中项 |
| 搜索框为空时按 `1-8` | 直接启动对应序号的结果 |
| 输入关键字后追加数字 | 结果不变或为空时直接启动原列表对应序号的结果 |
| `#` + 数字（如 `#3`） | 明确执行当前结果的第 N 行 |
| `Ctrl+数字` | 在主界面直接启动对应序号的结果 |
| `Ctrl+L` | 切换最近使用列表 |
| `Ctrl+S` | 在文件搜索中把结果转为快捷项（弹卡片确认） |
| `Ctrl+M` / `Ctrl+,` | 在主界面打开快捷项管理或设置 |
| `Esc` | 返回上一级。在主搜索框先清空内容，再按一次隐藏窗口 |

## 升级与数据

升级便携版前，右键单击托盘图标，选择「退出」。用新版本的 `mxrun.exe` 替换原文件，**保留原目录中的 `portable.txt` 和 `data\` 文件夹**，再启动 MxRun。

便携版把快捷项、设置和历史记录保存在 `data\`。如果程序旁没有 `portable.txt`，默认数据目录为 `%APPDATA%\MxRun\`。迁移前请退出程序，备份整个数据目录。

## 从源码构建

在 Windows 上安装 Rust stable（`x86_64-pc-windows-gnu`），将 MinGW-w64 的 `bin` 目录加入 `PATH`，然后在仓库根目录运行以下命令。

```powershell
cargo test --locked
cargo build --release --locked
```

生成的程序位于 `target\release\mxrun.exe`。更多细节见[架构设计](docs/架构设计.md)、[桌面验证记录](docs/桌面验证记录.md)和[性能测试](docs/性能测试.md)。

## 致谢

MxRun 的数字选行、空格启动和参数输入借鉴了 AltRun 的键盘操作习惯。感谢 AltRun 作者。

本项目使用 Rust 开发，采用 [MIT 许可证](LICENSE)。
