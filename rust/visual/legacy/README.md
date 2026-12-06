# 旧版界面参考截图

此夹具以 HotPE_Client 的 `86bc29c` 源码为基线。它在独立目录中复制 React 页面，替换配置、磁盘、下载、更新和 Electron 接口，再用 Chromium 渲染实际旧页面。测试服务器绑定回环地址，浏览器拦截所有非本地请求。旧文档页的远程 iframe 因此只作为页面外壳参考。

需要 Node.js、npm、Python Playwright 和 Chromium。项目中的 Rust 客户端和原生截图脚本可独立运行。

旧版源码不在 `main`，需要先检出归档分支，再指定独立的临时目录。

```sh
git worktree add --detach /workspace/work/hotpe-legacy-source origin/archive/electron-20261206
python rust/visual/legacy/prepare.py \
  --source /workspace/work/hotpe-legacy-source \
  --work-dir /workspace/work/hotpe-legacy-reference
cd /workspace/work/hotpe-legacy-reference
npm ci --ignore-scripts --no-audit --fund=false
npm run build
python capture.py
```

`shots/` 中保存首页、安装页、模块页、任务页、文档外壳和设置的参考图片。大部分是 900×640 深色。首页包含 800×600 下的 125% 缩放截图和单独的浅色状态。`SettingSystemDark` 和 `SettingSystemLight` 选择系统 PE，显示两种主题下的启动等待时间输入框。首页 JSON 还记录元素尺寸、样式和 Chromium 实际选择的字体。

`UpdateDark` 和 `UpdateLight` 用同一份更新元数据触发旧首页的确认弹窗。对应的 Rust 截图为 `update-dialog-1.png` 和 `update-dialog-light-1.png`，使用相同的版本、Markdown、日期及大小。

`UsbInstallConfirmDark` 和 `UsbRestoreConfirmLight` 从旧 U 盘页点击实际按钮并打开对应的旧版警告。夹具在确认对话框结束后返回，测试使用固定磁盘数据。对应的 Rust 截图为 `usb-confirm-1.png` 和 `usb-restore-confirm-1.png`，警告还显示将要操作的目标设备。

`HPMMgrLongPreinstall` 和原生 `hpm-manage-long-preinstall-1.png` 使用相同的长模块名，检查「预装」标签的位置和可读性。

可用 `python capture.py Home HPMDl` 仅刷新指定场景。若 Chromium 在其他位置，传入 `--chromium /path/to/chromium`。
