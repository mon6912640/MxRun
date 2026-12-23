# 打一个可以直接发给朋友的便携包。
#
# 产物：dist\MxRun-v<版本>-portable.zip
#   内容（解压即用，数据跟着文件夹走）：
#     mxrun.exe        主程序
#     portable.txt     声明便携模式 → 数据写到同目录的 data\ 里（删除它则用 %APPDATA%）
#     上手说明.txt      给朋友看的三步 + 常见问题
#     LICENSE          许可证
#     版本.txt         版本与构建时间（"我到底在跑哪一版"这个问题靠它回答）
#
# 用法：
#   powershell -ExecutionPolicy Bypass -File tools\package-portable.ps1
#   powershell -ExecutionPolicy Bypass -File tools\package-portable.ps1 -SkipBuild

param(
  [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$cargo = "$env:USERPROFILE\.cargo\bin\cargo.exe"
if (-not (Test-Path $cargo)) { $cargo = 'cargo' }
$env:PATH = "D:\work\mingw64\bin;$env:USERPROFILE\.cargo\bin;$env:PATH"

# 仓库里的 .ps1 必须是 UTF-8 with BOM：PowerShell 5.1 读无 BOM 的 UTF-8 会按 GBK 解析，
# 中文注释当场变成语法错误。这个坑踩过四次（改脚本的编辑工具会把 BOM 剥掉），
# 所以打包前把 tools\ 整个过一遍 parser —— 别把跑不起来的脚本发出去。
foreach ($s in (Get-ChildItem (Join-Path $PSScriptRoot '*.ps1'))) {
  $bytes = [System.IO.File]::ReadAllBytes($s.FullName)
  $hasBom = $bytes.Length -gt 3 -and $bytes[0] -eq 0xEF -and $bytes[1] -eq 0xBB -and $bytes[2] -eq 0xBF
  $err = $null
  [void][System.Management.Automation.Language.Parser]::ParseFile($s.FullName, [ref]$null, [ref]$err)
  if ($err -and $err.Count) { throw "脚本语法错误：$($s.Name) —— $($err[0].Message)" }
  if (-not $hasBom) { throw "脚本缺 UTF-8 BOM（PowerShell 5.1 会按 GBK 解析）：$($s.Name)" }
}
Write-Host 'tools\*.ps1：BOM 与语法自检通过' -ForegroundColor DarkGray

if (-not $SkipBuild) {
  Write-Host '先跑测试，再构建 release…' -ForegroundColor Cyan
  Get-Process *mxrun* -ErrorAction SilentlyContinue | Stop-Process -Force   # exe 被占用会 os error 5

  # ⚠️ 成败只看 `$LASTEXITCODE`，不要开着 `$ErrorActionPreference = 'Stop'` 去调 cargo：
  # PowerShell 5.1 把子进程写到 **stderr** 的每一行都包成 ErrorRecord（cargo 正常编译
  # 也往 stderr 写），Stop 会当场把脚本打断 —— 2026-10-13 第一次打包 v0.1.1 就是这么
  # 在"编译成功"之后自己中止的。原生命令用 `cmd /c` 跑，退出码才是唯一判据。
  cmd /c "`"$cargo`" test > `"$root\.package-test.log`" 2>&1"
  if ($LASTEXITCODE -ne 0) {
    Select-String -Path "$root\.package-test.log" -Pattern 'FAILED|panicked|^error' | Select-Object -First 10 |
      ForEach-Object { Write-Host "   $_" -ForegroundColor Red }
    throw '测试没全过，不打包（先修好再发）'
  }
  Select-String -Path "$root\.package-test.log" -Pattern 'test result:' |
    ForEach-Object { Write-Host "   $($_.Line.Trim())" }

  cmd /c "`"$cargo`" build --release > `"$root\.package-build.log`" 2>&1"
  if ($LASTEXITCODE -ne 0) {
    Get-Content "$root\.package-build.log" -Tail 15 | ForEach-Object { Write-Host "   $_" -ForegroundColor Red }
    throw '构建失败'
  }
  Get-Content "$root\.package-build.log" -Tail 1 | ForEach-Object { Write-Host "   $($_.Trim())" -ForegroundColor DarkGray }
}

# Cargo's target-dir is `.local/target` (see .cargo/config.toml).
$exe = Join-Path $root '.local\target\release\mxrun.exe'
if (-not (Test-Path $exe)) { throw "找不到 $exe" }

# 图标资源是"静默失败"型缺陷：build.rs 缺 windres 时只发一条 cargo:warning，exe 照样能编出来。
# 所以发之前必须读一遍 exe 的资源表（§2.50）。
$iconCheck = Join-Path $root 'tools\verify-icon.ps1'
if (Test-Path $iconCheck) {
  Write-Host '校验 exe 里的图标资源…' -ForegroundColor Cyan
  powershell -NoProfile -ExecutionPolicy Bypass -File $iconCheck -Exe $exe | ForEach-Object { Write-Host "   $_" }
  if ($LASTEXITCODE -ne 0) { throw '图标没进 exe（检查 windres/rc.exe 是否在 PATH 上），不打包' }
}

# 版本号从 Cargo.toml 读，别手写（手写迟早和代码不一致）
$version = (Select-String -Path (Join-Path $root 'Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"').Matches[0].Groups[1].Value
$built = (Get-Item $exe).LastWriteTime.ToString('yyyy-MM-dd HH:mm')
$sizeMB = [math]::Round((Get-Item $exe).Length / 1MB, 2)

$stage = Join-Path $root "dist\MxRun-v$version"
$zip = Join-Path $root "dist\MxRun-v$version-portable.zip"
Remove-Item $stage -Recurse -Force -ErrorAction SilentlyContinue
Remove-Item $zip -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force -Path $stage | Out-Null

Copy-Item $exe (Join-Path $stage 'mxrun.exe')
# 便携模式声明文件：内容无关紧要，存在即可
Set-Content -Path (Join-Path $stage 'portable.txt') -Value '便携模式：数据保存在同目录的 data\ 文件夹里' -Encoding UTF8
if (Test-Path (Join-Path $root 'LICENSE')) { Copy-Item (Join-Path $root 'LICENSE') $stage }

Set-Content -Path (Join-Path $stage '版本.txt') -Encoding UTF8 -Value @"
MxRun v$version
构建时间：$built
可执行文件大小：$sizeMB MB
打包时间：$(Get-Date -Format 'yyyy-MM-dd HH:mm')

程序启动后，日志里也会写一行 "startup: exe built $built"，
在「设置 → 关于」中可查看版本号和构建时间。
"@

Set-Content -Path (Join-Path $stage '上手说明.txt') -Encoding UTF8 -Value @"
MxRun v$version —— 三步开始用
=====================================

1) 将便携包解压到固定目录，保留 portable.txt 和 data\ 文件夹。
2) 双击 mxrun.exe，输入 jsj，选中「计算器」后按 Enter。
3) 按 Alt+F1 再次呼出。点击右上角的齿轮打开设置，点击四宫格管理快捷项。
   可在「设置 → 常规」修改热键或开启静默自启，也可右键单击托盘图标打开菜单。

常用操作
-------------------------------------
Alt+F1          呼出或隐藏
Enter / 空格    启动选中的应用
Ctrl+数字       启动对应序号的结果，空框时也可直接按数字
Ctrl+M          打开快捷项管理
Ctrl+,          打开设置
F2              编辑选中项
F5              扫描并修复，未修复项可在「快捷项管理 → 失效」中处理
Ctrl+L          切换最近使用列表
Esc             返回、清空或隐藏
=100/8          计算表达式
@报告           搜索本机文件和目录

配置文件搜索
-------------------------------------
任选一种索引工具，然后在「设置 → 文件搜索」中检测或指定路径。
- 启动 Everything，并下载命令行工具 es.exe。
- 启动 anything，保留便携包中随附的 ae.exe。
其他启动功能无需安装文件索引工具。

常见问题
-------------------------------------
Q: 如何确认下载的文件完整？
A: 核对 ZIP 的 SHA256 和 GitHub 发布页提供的校验值，确认下载来源。

Q: 某个快捷方式双击能用，从 MxRun 里却起不来（窗口一闪就没了）？
A: 这多半是"起始位置"的问题 —— 例如命令行是
   `python.exe -m 模块名` 或用了相对路径的快捷方式，必须**在它自己的目录里**启动。
   现在的版本会自动读取快捷方式的"起始位置"并照它启动。
   如果你那条是很早以前加的，**把桌面那个快捷方式再"发送到 → MxRun"一次**即可
   （同一个文件再加一次是"更新"，不会变成两条，启动次数也不会丢）。

Q: 数据在哪？
A: 便携模式（本包默认）= 程序旁边的 data\ 文件夹。
   删掉 portable.txt 就用 %APPDATA%\MxRun（那种模式数据不跟着走）。
   两种模式别混用，否则会有两份数据。

Q: 怎么彻底卸载？
A: 托盘 → 设置里关掉"发送到菜单 / 右键菜单 / 开机自启"，
   再删掉整个文件夹即可（没有安装程序，注册表里只留上面三项，都已关掉）。

Q: 怎么升级？
A: 从托盘退出 MxRun，备份 data\ 后替换 mxrun.exe，保留 portable.txt 和 data\。
   程序启动时会备份数据库，最近 10 份保存在 data\backups\。
"@

Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $zip -CompressionLevel Optimal

$hash = (Get-FileHash $zip -Algorithm SHA256).Hash
Set-Content -Path "$zip.sha256" -Encoding ASCII -Value "$hash  $(Split-Path $zip -Leaf)"

Write-Host ''
Write-Host '打包完成：' -ForegroundColor Green
Get-ChildItem $stage | ForEach-Object { Write-Host ("   {0,-16} {1,8:N1} KB" -f $_.Name, ($_.Length / 1KB)) }
Write-Host ''
Write-Host "   → $zip  ($([math]::Round((Get-Item $zip).Length / 1MB, 2)) MB)"
Write-Host "   → SHA256: $hash"
Write-Host ''
Write-Host '发给朋友：把 zip 给他，让他解压到固定目录后双击 mxrun.exe 即可。' -ForegroundColor Cyan
