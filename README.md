# Exreader

Exreader 是一个 OpenIDEA 插件。它将本地 TXT 正文分成短页，在 IDE 底部状态栏显示当前页和页码。

## 安装和使用

1. 使用支持插件 API 1.19 的 OpenIDEA（以 v0.1.56 的 SDK 构建）。
2. 在 OpenIDEA 的「设置 → 插件」中选择「从磁盘安装插件」，打开 `ayajirinko.exreader-0.4.4.oiplugin`。
3. 正文未显示时，点击底部状态栏的 **E** 并选择「导入 TXT」，也可随时在命令面板运行 **Exreader: 打开 TXT**。在弹出的窗口选择本地文件、字符集和章节正则，然后点击「导入 TXT」。

| 操作 | Windows / Linux | macOS |
| --- | --- | --- |
| 打开 TXT 导入面板 | Ctrl+Alt+Shift+F5 | Cmd+Option+Shift+F5 |
| 上一页 | Ctrl+Alt+Shift+F6 | Cmd+Option+Shift+F6 |
| 下一页 | Ctrl+Alt+Shift+F7 | Cmd+Option+Shift+F7 |
| 显示或隐藏正文 | Ctrl+Alt+Shift+F9 | Cmd+Option+Shift+F9 |
| 上一章、下一章 | 无默认绑定 | 无默认绑定 |

正文显示时，点击 **E** 可翻到下一页。正文隐藏后，点击 **E** 可从菜单恢复正文、导入 TXT 或打开当前书的章节目录。点击状态栏正文也可通过菜单翻页、跳章、隐藏或重新导入。在正文菜单中选择「章节目录」，或运行 **Exreader: 章节目录**，可打开目录并直接跳到所选章节首页。隐藏期间翻页键保留当前阅读位置，恢复显示后可继续阅读。所有动作都可在命令面板搜索。

点击 OpenIDEA 右侧工具窗口栏的 **Exreader** 图标，即可使用「上一页」「下一页」「上一章」「下一章」按钮。正文显示时，面板也会显示当前章节和页码。

### 修改快捷键

在「设置 → 按键映射（Keymap）」中搜索 **Exreader**，或展开「插件 → Exreader」。右键点击要修改的动作，选择「添加键盘快捷键」，录入新组合键，然后应用。要替换默认快捷键，可在同一菜单移除原绑定。还原时使用「重置快捷键」。OpenIDEA 负责保存用户的按键映射。

OpenIDEA API 1.19 限制插件声明的默认按键。可在按键映射中手动将上一页设为 `PageUp`、下一页设为 `PageDown`，并为「显示或隐藏正文」分别添加 `NumLock` 和 `End` 两条独立绑定。按任意一个键即可切换正文显隐。

「设置 → 插件 → Exreader → 快捷键」也提供修改指引。

导入时默认根据 BOM 识别 UTF-8 和 UTF-16，无 BOM 则按 UTF-8 读取。GBK 文件可手动选择 **GB18030 / GBK**。章节正则逐行匹配，默认识别「第一章」「卷一」「Chapter 1」「1. 序幕」等标题。可输入自己的 JavaScript 正则（无需斜杠），例如 `^第[0-9]+节`，也可清空正则连续阅读。

TXT 没有插件设定的总大小上限，可导入的大小取决于磁盘空间。导入时流式读取文件，将章节正文写入插件私有缓存。长章节会继续分段存储，翻页时只读当前段。换行和连续空白会折叠为单个空格。

`storage` 权限用于保存阅读进度和缓存索引。正文缓存在插件私有目录，使用两个可复用的缓存区，使导入失败时仍能读原书。导入通过系统文件选择器读取选中的文件。插件无需全盘访问或网络权限。运行 **Exreader: 清除已导入正文** 可清空两个缓存区及阅读进度。

## 构建

准备支持 `wasm32-wasip2` 的 Rust stable 工具链和 OpenIDEA v0.1.56 的 `openidea-plugin` CLI。在仓库根目录执行：

```sh
rustup target add wasm32-wasip2
cargo test --locked
openidea-plugin build
openidea-plugin pack . --out dist/ayajirinko.exreader-0.4.4.oiplugin
openidea-plugin check dist/ayajirinko.exreader-0.4.4.oiplugin
```

本地开发可运行 `openidea-plugin link .`，然后在 OpenIDEA 的插件设置中重新加载。
