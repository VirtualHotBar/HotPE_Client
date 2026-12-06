# HotPE Client Rust 迁移与验收

旧版行为以 `86bc29c659fa33d29bde27353896552e16ab8134` 为基准。新版使用 Rust 处理业务和系统操作，使用 Slint 编译原生界面。验收覆盖页面布局、交互、用户数据、安装介质和发行升级。文档入口使用系统 WebView，并提供默认浏览器回退。

源码对照能确认现有路由、文案、文件协议和调用路径。Linux 截图能确认指定状态的界面渲染。实际启动、磁盘写入、BCD 与自更新以 Windows 验收记录为准。表中条目是验收要求，执行结果记在文末。

## 旧版界面和行为基准

| 界面 | 要保留的外观与交互 | 验收场景 |
| --- | --- | --- |
| 启动 | 居中加载图标和启动提示，检查环境、检查更新。离线提示可确认后继续。多个安装时弹出选择，确认后刷新当前 PE 设置与 HPM。 | 正常启动、离线、无 PE、一个 PE、多个 PE、扫描出错。启动过程中窗口可拖动，失败时可查看原因。 [启动页](../src/view/index.tsx) · [启动流程](../src/view/controller/init.ts) · [PE 选择](../src/view/page/setting.tsx#L169) |
| 窗口和导航 | 可缩放的无边框窗口，初始 900×640、最小 800×600。40 px 标题栏包含标志、名称、模块搜索、最小化和关闭。顶部空白区域可拖动，控件保持可点击和聚焦。左栏约 170 px，默认展开安装和模块组，可折叠，任务数徽标上限显示为 99。安装等操作期间导航提示等待，在线目录为空时提示模块下载不可用。 | 对照全部九个路由的入口、名称和选中态。验证侧栏展开与折叠、任务计数 0／1／超过 99、搜索提交和清空、导航锁定、窗口边缘缩放、最小化、关闭和重新启动。 [窗口](../src/main/index.ts#L36) · [标题栏](../src/view/layout/header.tsx#L22) · [导航](../src/view/app.tsx#L15) · [路由](../src/view/page/page.tsx#L17) |
| 首页 | 顶部欢迎语、可关闭公告和居中状态区。未下载时显示下载，未安装时显示三种安装入口，已就绪时显示模块下载、模块管理、PE 设置。下载时展示图标、进度、速度、大小和剩余时间。客户端与 PE 更新有版本信息、更新日志、时间、大小和确认弹窗。 | 分别加载未下载、未安装、就绪、请求中、下载中、成功、失败、公告显示与关闭、两类更新提议、用户取消和更新后重启完成提示。 [首页](../src/view/page/home.tsx) |
| 安装到系统 | 默认居中图标、标题和安装说明。已安装时显示检测结果，版本有差异时显示更新，同时提供卸载。安装和更新展示解压、复制、注册步骤及实时文字，卸载展示加载态。 | 无镜像提示、首次安装、已有本版、已有旧版、更新、卸载、步骤错误、任务结束后选项刷新。 [系统安装页](../src/view/page/setup/setupToSys.tsx) |
| 安装到 U 盘 | 居中 U 盘图标、说明、约 400 px 的设备选择框和刷新入口。选项显示磁盘序号、名称、容量、盘符。无盘显示占位；普通 U 盘提供安装；旧 HotPE 盘提供免格更新和还原；已是当前版仍可还原。保留写入或还原前确认、解压／制作／清理进度和还原加载态。 | 无盘、插入、拔出、刷新、多个盘、普通盘、新旧 PE 盘、确认／取消和操作异常，并在每次完成后重新扫描。 [U 盘安装页](../src/view/page/setup/setupToUDisk.tsx) · [U 盘工作流](../src/view/controller/Install/toUDisk.ts#L94) |
| 生成 ISO 镜像 | 保留居中光盘图标、说明和开始按钮。原生保存对话框提供建议文件名、ISO 筛选和取消行为，复制阶段有加载提示，结束显示路径或失败信息。 | 无源镜像、取消、覆盖提示、中文和空格路径、大文件、同一路径、权限不足、磁盘空间不足。比较源与输出哈希。 [ISO 页](../src/view/page/setup/makeISO.tsx) · [保存对话框](../src/main/index.ts#L89) · [ISO 工作流](../src/view/controller/Install/makeISO.ts) |
| 下载模块 | 目录页内约 120 px 分类栏，长列表用约 70 px 的可见行渲染。条目显示名称、版本、作者、容量、简介，过长内容省略并可查看全文。行内显示下载、已安装、进度或失败。标题栏回车跳到搜索分类，按名称、简介、作者作不区分大小写匹配，跳过推荐分类。 | 空目录、正常分类、多行滚动、无结果、输入法组合与回车、清空搜索、已装或已禁用模块、新任务、进行中和失败。 [下载模块页](../src/view/page/hpm/hpmDl.tsx) |
| 模块管理 | 已启用和已禁用两组默认展开，标题显示数量。条目显示名称、版本、作者、容量和预装标记。启用条目可禁用和删除，禁用条目可启用和删除。 | 空列表、分组折叠、预装与用户模块、大小写不同后缀、文件被锁定、同名冲突、启用、禁用、删除、切换 PE 安装后刷新。 [模块管理页](../src/view/page/hpm/hpmMgr.tsx) · [文件操作](../src/view/controller/hpm/setHpm.ts) |
| 任务管理 | 保留请求中、下载百分比、速度、预计时间、已下和总容量、失败详情。失败项可重试，任务可取消，成功后从任务列表移除并刷新模块列表及徽标。 | 至少两个并发任务、单条取消、失败重试、导航离开后返回、快速反复点击、任务期间切换目标 PE 或拔盘。 [任务管理页](../src/view/page/hpm/taskMgr.tsx) · [下载队列](../src/view/controller/hpm/hpmDl.ts) |
| 文档 | 保留侧栏「文档」与设置「HotPE 文档」入口，优先用系统原生 WebView 窗口打开官方站点。 | 验证 WebView 可用及初始化失败两条路径，并检查两个入口、相同 URL 和浏览器回退次数。固定的原生文档保留在视觉与离线回归夹具。 [旧文档页](../src/view/page/docs.tsx) · [启动器](../rust/src/docs_window/mod.rs) |
| 设置 | 默认展开 PE 设置、客户端设置、关于。PE 设置有 JPG 选择和预览，系统安装可设置 3–600 秒引导等待。客户端设置有 16／32／64／128 下载线程、浅色／深色／跟随系统、当前目标 PE 和切换入口。保留两组保存动作、项目链接、版本和配置文件编辑入口。 | 路径无效与图片取消、壁纸预览与重启后持久化、系统与 U 盘设置差异、选择多个 PE 中任一项、自动主题和显式主题、分别保存两组配置、无 PE 时提示、日志与诊断入口。 [设置页](../src/view/page/setting.tsx) · [设置保存](../src/view/controller/setting/setting.ts) · [主题](../src/view/controller/setting/themeMode.ts) |

### 文档与外部链接

两个入口统一打开 `https://docs.hotpe.top/`。Windows 由桌面 Shell 启动 `asInvoker` 文档窗口，加载已安装的 WebView2。Linux 文档窗口动态加载系统 WebKitGTK。启动或初始化失败时调用默认浏览器打开同一地址，Windows 直接使用系统 Shell 的 `ShellExecuteExW`。Shell 拒绝请求时报告其错误。正常关闭和普通网页网络错误沿用 WebView 行为。在文档中点击需要新窗口的 HTTP(S) 链接时，由默认浏览器打开目标地址。项目站点和其它外部链接沿用系统默认处理程序。随源码保留 34 篇固定文档及索引，用于 `--fixture` 的离线渲染和原生界面对照。 [文档启动器](../rust/src/docs_window/mod.rs) · [浏览器回退](../rust/src/docs_window/fallback.rs) · [夹具来源](../rust/help/README.md) · [官方文档](https://docs.hotpe.top/)

旧版开发工具依赖 Chromium。新版用原生日志、错误详情和诊断入口保留排查用途。旧版设置页的「测试」调用为空，迁移时按旧操作入口和实际行为核对。 [错误显示](../src/view/controller/log.ts) · [旧测试入口](../src/view/controller/test.ts)

## 业务与数据验收

| 模块 | 兼容要求 | 通过条件 |
| --- | --- | --- |
| 工作目录与配置 | 旧便携目录 `resources/config.json`、`resources/files/pe`、`resources/files/client`、`resources/temp`、`resources/tools`。保留服务器设置、下载线程、主题、引导等待等用户偏好。检测到的磁盘、临时任务进度和在线结果重新获取。 | 从没有配置、只有部分字段、完整旧配置、无效 JSON、含额外字段或不同工作目录启动。保存以原子替换完成，权限不足或异常退出后旧文件可恢复。路径测试覆盖中文和空格。 [旧配置](../src/view/services/config.ts) |
| 磁盘探测与安装发现 | 从磁盘、分区、盘符和固件识别现有安装，区分系统卷与 USB。旧 PE 文件名是 `HotPE\confi.ini`，保留 `[information]`、`Installation_Method`、`ReleaseVersion` 和 `HotProgMods` 路径。单独验证旧模块目录兼容。 | 空盘、单个、多盘、卷无盘符、盘符变化、MBR、GPT、USB 外置磁盘、虚拟盘符、异常输出、USB 热插拔、多个同版本安装、旧安装配置内容。目标选择后设置和模块一致。 [磁盘枚举](../src/view/utils/disk/diskInfo.ts) · [本地扫描](../src/view/controller/condition.ts) · [INI](../src/view/utils/utils.ts#L38) |
| 在线资源与公告 | 公告、在线 HPM 分类、客户端和 PE 更新响应兼容旧 API。独立比较客户端版本与已验证 PE 镜像版本，下载使用相应资源的 URL、文件名和大小。保留离线使用本地镜像和模块。 | 旧 API 夹具、无网络、超时、格式异常、空目录、版本相同与分别落后、两种更新同时可用、中文标题与 Markdown、远端文件名非法、资源下载失败不覆盖有效缓存。 [在线调用](../src/view/controller/online/online.ts) · [更新检查](../src/view/controller/update.ts#L13) · [下载入口](../src/view/controller/dlRes.ts) |
| 下载和任务 | 保留多线程下载偏好、可续传的部分内容、进度、取消、错误和重试。每项绑定发起时目标卷身份和文件，新任务从结构化更新推送到页面。完成验证后才发布最终文件名。 | 测试中断、续传、服务器不支持续传、取消清理、重试、磁盘满、重定向、无效证书、目标拔出、同文件名多个卷。取消与完成竞争时只能有一个终态。 [旧下载适配](../src/view/utils/aria2/aria2.ts) · [HPM 任务](../src/view/controller/hpm/hpmDl.ts) |
| HPM 与旧资料 | `HotProgMods/*.HPM` 启用，`*.HPM.off` 禁用；比较名称时兼容原大小写处理。旧 `HotPEModule` 的用户模块迁入新目录，确认目的文件就位后清理旧目录。保留预装标识、壁纸、使用者数据和无法识别的合法文件。 | 旧版真实样本或规则夹具，多次执行迁移可安全重试。失败保留源，冲突可诊断。启用、禁用、删除后 UI 立即反映磁盘状态。 [模块识别](../src/view/controller/hpm/checkHpmFiles.ts) · [旧目录迁移](../src/view/controller/hpm/hpm.ts#L60) |
| ISO 与解包 | 「生成 ISO 镜像」在当前旧版实际复制已有 ISO。USB／系统安装需从 ISO 取指定文件。只认验证完成且可读的镜像，临时空间按独立任务管理。 | 导出前后内容相同。压缩包丢失、损坏、缺引导文件和空间不足都有失败结果。失败或取消只清理本任务临时文件，保留上一份可用镜像。 [ISO 工作流](../src/view/controller/Install/makeISO.ts#L24) · [旧解包](../src/view/utils/utils.ts#L69) |
| 系统 PE | 系统卷保留 `HotPE\boot.WIM`、`boot.sdi`、配置、模块。兼容旧版登记的引导条目，启动模式选择对应 EFI 或 Legacy loader。更新保留模块；卸载删除 HotPE 自有文件和条目。设置 BCD 等待时间遵循已选择的系统安装。 | UEFI、Legacy 两个快照环境分别安装、重启进入 HotPE、重启到默认 Windows、升级后再次引导、卸载。验证原有 BCD 默认项和其他系统记录；模拟复制、注册、卸载过程中失败和重试。 [系统安装流程](../src/view/controller/Install/toSystem.ts) |
| U 盘制作 | 保留首个 exFAT 数据分区、第二个 FAT32 EFI 分区和兼容引导布局。验证分区、启动文件、配置和驱动器盘符。优先使用 DiskPart，重新验证设备后可执行旧版 FBinst RAW 清理和 PartAssist 分区。已挂载的活动 FAT32 EFI 卷在原生写入被拒绝、PartAssist 写入失败后，可经设备身份和文件标记核对尝试 OmniFs，并通过卷 GUID 校验启动载荷。无可验证卷路径的写入，以及数据卷的 PartAssist 和 OmniFs 回退，仍待补齐及验收。 | 在可丢弃的物理 USB 和 Windows VM 的独立测试磁盘验证分区和文件。测试使用实际启动菜单在 UEFI 和 Legacy 进入 PE。覆盖文件系统异常、过小磁盘、多个相同设备、确认后拔插、目标身份变化、无权限、备用工具和半途失败。 [旧版 USB 制作](../src/view/controller/Install/toUDisk.ts#L20) · [原生实现](../rust/src/platform/windows/usb.rs) |
| U 盘免格更新与还原 | 免格更新可重建 EFI，保留数据分区、用户文件、模块与设置。还原经确认后移除 PE 启动布局，恢复常规 exFAT 数据盘。所有写操作开始前再次确认设备身份。 | 从旧版制作的 U 盘更新后继续启动。用哨兵文件比较用户数据和已禁用模块，校验卷容量与文件系统。还原与取消分别验证。若更新中断，记录实际完成的步骤和恢复入口。 [免格更新](../src/view/controller/Install/toUDisk.ts#L270) · [还原](../src/view/controller/Install/toUDisk.ts#L207) |
| 客户端自更新与分发 | 保留版本判断、确认、下载进度、验证、重启和升级完成提示。旧版包为 `HotPE_Client.7z`，根目录 `HotPE_Client/`，可执行文件 `HotPE_Client.exe`。Windows 可运行发行物保留工具资源、图标、权限清单。 | 用旧客户端验证明确支持的升级路径，包含数据导入。用新版本验证其自身升级、错误架构、包损坏、中断、回退、首次启动失败、成功重启和更新标记。比较用户配置与缓存保留。最终包在无 Node、Electron、Chromium 和 WebView2 的目标环境运行核心功能。 [Forge](../forge.config.js) · [旧打包](../scripts/maker-7z.js) · [旧更新脚本](../resources/tools/update/update.bat) |

Windows 构建需要分开记录产物架构、系统版本及固件模式。旧命令指定 `ia32`，但资源中 `BootMode.exe`、`CxDir.exe`、`BOOTICE.exe` 和 `7z.exe` 为 x64，`hdd.exe`、`aria2c.exe` 和 `PartAssist.exe` 为 x86。运行真实 32 位 Windows 或裁剪后的 WinPE 时，逐个验证工具架构、运行库与系统 API。能制作用于引导 WinPE 的介质，与客户端自身在 WinPE 内运行是两项独立验收。 [旧构建命令](../package.json#L6) · [Windows PE 的架构说明](https://learn.microsoft.com/windows-hardware/manufacture/desktop/winpe-intro#limitations)

## 界面动作追踪

Slint 的操作回调由 `main.rs` 绑定到 `Controller::dispatch`。下表列出每个动作分派后的行为和现有证据。静态检查核对动作在界面、分派和本表中都有对应项。 [原生窗口](../rust/ui/main.slint) · [页面](../rust/ui/pages.slint) · [入口](../rust/src/main.rs) · [控制器](../rust/src/controller.rs)

| Slint 动作 | 界面到实现 | 验证证据 |
| --- | --- | --- |
| `navigate`、`search`、`query-changed` | 侧栏和首页使用 `navigate`，两个文档入口由同一个系统文档启动器分派。标题栏文字编辑和清除保留已展示的模块搜索结果，非空内容按 Enter 提交。清空后重新进入下载模块页时恢复默认分类。 | 旧版渲染夹具验证提交、清除和重新进入。原生输入、搜索模型和导航锁定均有回归证据。 [控制器测试](../rust/src/controller/integration_tests.rs) |
| `close`、`dismiss-notification` | 关闭窗口经 `close` 检查繁忙状态，结束活跃模块传输、保留续传状态并保存配置。任务管理里的主动取消会清理该任务自己的部分文件。通知关闭按钮和计时器清空提示。 | Linux 验证关闭时保留部分文件及分段记录，新控制器重新下载时读取同一记录。实际 aria2 回环验证续传请求和最终内容。繁忙及下载中的窗口关闭还有专门的 Windows 验收场景。 [窗口与控制器](../rust/src/controller.rs) · [界面回归测试](../rust/src/controller/integration_tests.rs) |
| `dismiss-notice` | 关闭首页公告后更新 `notice.show` 并写回旧配置格式。 | 测试覆盖相同公告刷新、重启、内容变化和未知字段。 [界面集成测试](../rust/src/controller/integration_tests.rs) |
| `download-pe` | 首页按钮根据 PE 元数据调用 `download_release`，经 aria2 下载、校验并刷新镜像缓存。 | Linux 使用受控的 aria2 替代进程验证进度、导航锁、缓存内容和首页更新。 [界面集成测试](../rust/src/controller/integration_tests.rs) |
| `select-drive`、`refresh-disks` | U 盘页选择并保存设备身份，刷新调用 `platform::probe` 并清除失效选择。 | Linux 夹具覆盖目标消失和扫描异常。真实枚举、热插拔和路径访问待 Windows。 [控制器测试](../rust/src/controller.rs) · [设备身份测试](../rust/src/platform/windows/inventory.rs) |
| `install-system`、`update-system`、`uninstall-system` | 系统安装页经 `install_prompt` 和 `run_install` 分派到 Windows 文件及 BCD 操作。完成后刷新安装状态。 | Linux 验证引导命令、目录回退和现有条目保护。写 BCD、重启、安装及卸载待 Windows。 [系统操作测试](../rust/src/platform/windows/system.rs) |
| `install-usb`、`update-usb`、`restore-usb` | 按钮提交选中设备的 ID，控制器核对当前目标。写入和还原共用带磁盘编号、容量和盘符的确认标签。免格更新直接进入进度。 | Linux 验证过期的选择请求和复用盘号的替换设备都被拒绝，并覆盖双分区和还原适用条件。实际写盘及引导待 Windows。 [界面集成测试](../rust/src/controller/integration_tests.rs) · [USB 计划测试](../rust/src/platform/windows/usb.rs) |
| `confirm` | 确定后执行暂存的介质操作或更新版本请求，取消后丢弃请求。确认弹窗按取消、确定、关闭顺序循环键盘焦点。 | Linux 原生测试覆盖 U 盘警告的默认取消、点击遮罩取消、触发按钮焦点恢复和确认时的目标核对。更新测试覆盖搜索焦点和文件回退，Windows 重启待测。 [界面集成测试](../rust/src/controller/integration_tests.rs) · [更新测试](../rust/src/online/update.rs) |
| `export-iso` | 生成页以 Windows 已知文件夹 API 取当前用户桌面作为默认目录，建议使用缓存镜像的文件名，调用 `local::export_iso` 复制并发布已验证的镜像。 | Linux 校验长文件名、导出字节和源缓存。Wine 正常启动后通过实际保存对话框验证取消及导出。真实 Windows 的对话框待实测。 [导出控制器](../rust/src/controller.rs) · [本地数据测试](../rust/src/local/tests.rs) |
| `select-category` | 模块目录更新当前分类，并由 `catalog_rows` 重建可见项目。 | 原生搜索回调测试验证选中分类和结果，目录夹具验证默认分类和列表。 [组件视图测试](../rust/src/controller/view.rs) · [视觉夹具](../rust/visual/fixtures.json) |
| `hpm-action`、`hpm-aux` | 下载页发起传输。管理页触发启用、禁用或删除。任务页取消、清理或重试。调用 `start_module`、`modify_hpm` 或任务取消分支。 | Linux 原生测试通过受控下载进程在两个测试卷启动同名模块，验证取消、失败、续传和目标绑定。发布后核对文件，并验证启用、禁用和删除在管理页刷新。实际 U 盘 HPM 操作待 Windows。 [界面集成测试](../rust/src/controller/integration_tests.rs) · [续传测试](../rust/src/online/hpm_resume.rs) |
| `pick-wallpaper`、`save-wallpaper-preview`、`save-pe-settings` | JPG 选择后显示预览，预览窗口通过类型化的 `rotate-wallpaper-left` 回调旋转显示图像，可另存原图。保存 PE 设置写入目标介质壁纸，系统安装还通过 `SetBootWait` 写 BCD。 | Linux 鼠标键盘测试覆盖预览、旋转、命中区域、重开复位、保存回调和等待时间输入。Wine 实际文件对话框覆盖打开、取消、旋转和原样另存。真实 Windows 对话框和 BCD 待实测。 [界面集成测试](../rust/src/controller/integration_tests.rs) · [本地数据测试](../rust/src/local/tests.rs) |
| `set-theme`、`save-client-settings` | 即时应用主题，通过旧配置保存主题和下载线程数。 | 原生回调验证主题和线程状态，本地测试验证旧配置读取及写回。跟随 Windows 系统主题待实测。 [控制器测试](../rust/src/controller.rs) · [配置测试](../rust/src/local/tests.rs) |
| `choose-pe-drive`、`cancel-pe-drive-choice`、`select-pe-drive` | 打开或关闭目标 PE 对话框。确认目标后读取模块与壁纸并刷新设置。 | Linux 验证多个目标时可点击选择，单目标时入口隐藏，扫描失败关闭选择。 [界面集成测试](../rust/src/controller/integration_tests.rs) · [控制器测试](../rust/src/controller.rs) |
| `show-log`、`self-test`、`edit-config` | 设置工具显示运行日志、客户端目录和镜像数量，或用系统编辑器打开配置。 | 入口及分派已静态核对。系统编辑器打开动作待 Windows。 [工具入口](../rust/ui/pages.slint) · [控制器](../rust/src/controller.rs) |
| `open-link` | 项目链接、编辑文档和更新日志中的 HTTP(S) 链接交给系统处理。 | 已静态核对协议限制与系统调用，Windows 默认处理程序待实测。 [控制器](../rust/src/controller.rs) |
| `help-search`、`help-open`、`help-link` | 原生文档夹具的搜索、目录和翻页更新文章，站内链接先查内置主题。正式入口由 `navigate` 打开系统文档窗口或浏览器。 | 原生回调和鼠标测试验证固定内容的搜索、内部跳转及翻页。 [界面集成测试](../rust/src/controller/integration_tests.rs) · [控制器测试](../rust/src/controller.rs) |

窗口拖动、缩放、最小化和侧栏展开由原生组件直接处理。Linux 快照覆盖展开与折叠状态。原生鼠标操作测试覆盖折叠侧栏悬停提示和进入 U 盘安装页。Windows 窗口命中区和任务栏交互待实测。 [窗口组件](../rust/ui/main.slint)

## 迁移中有意修正的旧行为

| 旧版现状 | 新版应达到的结果 |
| --- | --- |
| 一些命令失败时先兑现成功分支，再尝试报错；DiskPart 子命令失败仍可能退出为零，PACMD 大部分结果来自 GBK 日志。 | 读取退出码、输出和必要的后置磁盘状态，失败以失败提示，归还导航锁和资源。适配器分别识别工具的错误语义。 [命令执行](../src/view/utils/command.ts#L59) · [分区工具结果](../src/view/controller/Install/toUDisk.ts#L355) |
| 旧版用 OmniFs 向 exFAT 数据卷复制目录。实测工具退出 0 后改写长文件名和中文文件名，两份同前缀文件只留下第二份内容。 | Rust 通过原生文件接口保留完整路径和内容。回归覆盖两个同前缀长文件名、中文文件名、同名替换、原有同级文件和空目录。 [旧版回退](../src/view/controller/Install/toUDisk.ts#L165) · [原生数据复制和回归](../rust/src/platform/windows/usb.rs) |
| 系统安装用赋值表达式检查固件模式，Legacy 分支不会按预期执行。 | 独立检测 UEFI 与 Legacy，写入相应 loader 路径，在两种环境实测引导。 [旧固件分支](../src/view/controller/Install/toSystem.ts#L74) |
| 客户端更新使用 PE 文件名，更新脚本先删除旧文件及配置，然后检查待安装目录。 | 使用各自更新元数据，完整校验压缩包和新程序后替换，保护用户数据和上一版。旧协议向 Rust 的升级单独验证。 [客户端下载](../src/view/controller/dlRes.ts#L41) · [旧更新替换](../resources/tools/update/update.bat#L31) |
| ISO 选择依赖 `dir` 顺序，切换时立即删除其他档案；HPM 扫描用上一轮结果过滤部分下载。 | 按明确的数值版本选择完整资源，失败仍可使用上一份镜像。部分下载无法变成已安装模块。 [旧 ISO 扫描](../src/view/controller/condition.ts#L22) · [旧模块扫描](../src/view/controller/hpm/checkHpmFiles.ts#L10) |
| 全局设置修改大多在 UI 正常关闭时写出，系统主题事件会强制读自动主题。 | 独立保存客户端和 PE 设置，固定主题在系统主题变化时仍生效；仅自动主题随系统变化。 [旧设置](../src/view/controller/setting/setting.ts#L39) · [旧主题监听](../src/view/controller/setting/themeMode.ts#L30) |
| 磁盘常按可变化的索引指定，文件与命令拼接依赖当前路径和 ANSI 编码。 | 使用明确的设备身份与参数接口，支持中文／含空格路径。调用辅助程序时保留适用的代码页处理，并在需要时重新验证目标。 [路径检查](../src/view/controller/init.ts#L100) · [磁盘索引](../src/view/utils/disk/diskInfo.ts#L7) |
| 下载曾关闭 TLS 证书校验，公告和更新由有本地权限的 Web 渲染器处理。 | 原生渲染远端文本，根据输入类型验证路径与地址，保留 HTTPS 证书校验。客户端升级从 HTTPS 元数据获取摘要并验证。元数据缺少摘要时，下载全程强制 HTTPS，并核对归档输入、原生包结构及可执行文件架构。错误证书和实际服务端发布需要 Windows 集成验证。 [下载参数](../src/view/utils/aria2/aria2.ts#L46) · [旧渲染器配置](../src/main/index.ts#L36) |

## 执行顺序与验收工具

1. **固定基准。** 保存旧版 Windows 可执行工件和可重现输入。旧源码 `home.tsx` 导入了 `react-markdown`，检查基准构建时的依赖解析，把可运行的发布包或恢复构建及版本记入记录。旧版 README 截图覆盖一个界面状态，用它补充参考。 [旧首页导入](../src/view/page/home.tsx#L1) · [旧包清单](../package.json) · [旧截图](../README.md)
2. **建立原生页面与夹具。** 使用锁定的旧版 Semi 2.88.3 和 IconPark 1.4.2 做布局、边框、间距、图标与配色参考。统一基础控件的悬停、焦点、禁用和错误态。以旧程序实测确认中文字形、字号、换行和符号；应用里存在字体声明时还应核对实际使用。 [旧依赖锁](../bun.lock) · [旧样式](../src/view/index.css)
3. **接入业务。** 路由和任务状态由 Rust 维护。用单元及集成测试覆盖配置、协议、下载、磁盘扫描和每个页面动作，再用模拟 Windows 执行器校验可预测的分区／文件／BCD 调用次序和错误传播。
4. **验收 Windows 行为。** 使用干净环境和独立可丢弃设备，验证真实保存对话框、权限提升、USB 热插拔、BCD、引导启动与更新。基本矩阵为 Windows 10/11 x64、UEFI/Legacy、100%/125% 缩放、浅色／深色。现有发行目标的其他架构单独记录是否可打包和实际运行。
5. **打包并复核。** 测试新装、旧版本升级、自更新、回退与版本提示。检查实际发行物的文件列表、导入 DLL、运行依赖和进程树，核对第三方资源许可证。完成映射表中遗漏的动作和状态后再标记通过。

### Linux 快照与静态检查

使用 Linux 上的官方 `slint-viewer`，省略 `--backend` 就能用内置无窗口截图路径。`--size` 是逻辑像素。用对应状态的 JSON 固定模型数据、路径、版本和下载进度，避免网络和磁盘变化影响对照。

```bash
rust/visual/render.sh /path/to/slint-viewer /path/to/output
```

脚本从 `rust/visual` 读取快照夹具。单独检查某个状态时可直接调用 `slint-viewer --check`，或用 `--size 900x640 --load-data <夹具> --screenshot <输出>` 渲染。设置 `SLINT_SCALE_FACTOR=1.25` 可生成 125% 缩放快照。

旧版基准可用 [隔离截图工具](../rust/visual/legacy/README.md) 重建。工具给旧 React 渲染器注入固定配置和数据，阻止非本地 HTTP 请求及 Windows 操作。Chromium 只用于生成这组旧版对照。

保留每个路由的常态快照，并覆盖首页三态、下载错误、侧栏折叠、空列表、长中文、选择设备、安装步骤、确认弹窗、设置预览和深色模式。旧新版用相同窗口逻辑尺寸与测试数据。对照主体位置、边距、控件尺寸、对齐、颜色、可读性与裁切。Windows 上补查输入法、键盘焦点、滚动、系统文件对话框、窗口命中区和系统主题变化。跨系统字体抗锯齿差异用人工查看判定。 [Slint Viewer](https://docs.slint.dev/latest/docs/slint/guide/tooling/slint-viewer/)

在 Rust 工作区执行格式与静态检查、Linux 测试和 Windows 目标检查。构建与检查使用相同锁文件、资源和图形后端。Windows 目标检查验证编译配置，实际系统操作另按上表执行。

```bash
cargo fmt --manifest-path rust/Cargo.toml --all -- --check
cargo clippy --manifest-path rust/Cargo.toml --workspace --all-targets --locked -- -D warnings
cargo test --manifest-path rust/Cargo.toml --locked
cargo test --manifest-path rust/Cargo.toml --locked --no-default-features --features winit-software
cargo check --manifest-path rust/Cargo.toml --locked --no-default-features --all-targets --target x86_64-pc-windows-msvc
cargo check --manifest-path rust/Cargo.toml --locked --target x86_64-pc-windows-msvc
cargo check --manifest-path rust/Cargo.toml --locked --no-default-features --all-targets --target i686-pc-windows-msvc
cargo check --manifest-path rust/Cargo.toml --locked --no-default-features --features winit-software --all-targets --target i686-pc-windows-msvc
cargo build --manifest-path rust/Cargo.toml --locked --no-default-features --target x86_64-pc-windows-msvc --lib
python3 docs/check-rust-parity.py
```

`--no-default-features --all-targets` 的交叉检查走 Windows 核心业务路径；默认功能检查包含 GUI。

静态脚本要求 Python 3.11 或更新版本。脚本检查旧路由清单与 Slint 导航、内容及 JSON 夹具的对应，核对界面能提交的每个动作均有明确的 Rust 分派分支，确认帮助文章有对应源码和许可文件，并扫描锁文件中的常见浏览器运行时依赖。业务执行、视觉比对和 Windows 操作继续按上表验收。对动态任务分别检查请求、进度、终止、刷新与关闭窗口后的进程和文件状态。 [静态脚本](check-rust-parity.py)

### Windows 实机记录

在每个真机或虚拟机快照中记录软件构建哈希、系统版本和架构、固件模式、系统语言及媒体类型。从源码目录在 Windows PowerShell 5.1 中调用只读采集脚本。省略 `-DiskNumber` 可记录所有磁盘，加入 `-IncludeBcd` 可录入 BCD 枚举结果。 [采集脚本](../rust/capture-windows-evidence.ps1)

```powershell
.\rust\capture-windows-evidence.ps1 -CandidateDirectory 'C:\Test\HotPE_Client' -DiskNumber 2 -IncludeBcd |
    Set-Content -Encoding UTF8 .\hotpe-evidence.json
```

在 USB 插入和拔出时各记录一次清单，并与客户端刷新结果核对。虚拟机用 USB 透传接入可丢弃设备，确认 `Get-Disk` 报告的总线类型为 `USB`。制作后比对数据和 EFI 分区的 `MbrTypeHex`、`IsActive`、盘符及文件系统。在系统安装、更新、卸载及其测试故障前后核对默认启动项、显示顺序、超时、HotPE 加载器及内存盘项。记录每次重启进入的系统，分开标记 UEFI 与 Legacy。脚本会将版型不支持或权限不足的数据项记录为 `unavailable`。共享记录时可省略 BCD 中的本机设备路径。 [清单实现](../rust/src/platform/windows/inventory.rs) · [BCD 实现](../rust/src/platform/windows/system.rs)

## 验收记录

| 项目 | 结果 |
| --- | --- |
| 旧版源码基准 | 已读取 `86bc29c` 的路由、动作、文件和升级协议，已与上表逐项对应。 |
| Linux 原生渲染工具 | 已在 Debian 13 验证 Slint Viewer 1.19.1 在无显示服务器时生成可读中文 PNG，已确认 JSON 注入和 125% 缩放。该记录来自独立测试组件。 |
| 原生文档语法 | 已用 Slint Viewer 1.19.1 语法检查全部 34 篇嵌入文档的原生显示内容，并运行 Rust 文档模块的 2 项测试。实际导航与外部媒体交互列入界面验收。 |
| README 暗色首页对照 | 已在 800×600 逻辑像素和 125% 缩放下生成 1000×750 快照，与旧 README 截图比较。主栏位置、欢迎语位置、主要按钮行接近；Linux 表情样式和字体细节仍有可见差异。README 旧图未展示当前 Electron 源码中的搜索框。 |
| 路由与动作静态检查 | 通过，覆盖 9 个旧路由、35 个原生动作的界面、分派和追踪表、壁纸旋转回调的三级转发、45 个快照夹具、34 篇帮助文章、93 个索引标题、824 条排序用例及 Cargo 锁文件。用缺失分派、缺失转发、无法追踪的动态回调、验收表差异、损坏的索引或不完整的查询夹具验证检查会报错。 |
| Linux U 盘安装失败通知 | 使用旧版 Semi 的圆形感叹号，验证深色 100% 和 125% 原生快照。100% 下错误图标的红色范围与旧版同组件一致。全量重渲染 43 个夹具共生成 86 张图。和上一轮共有的 84 张中，82 张逐像素一致，任务管理的两张截图只改变错误图标。新增两张覆盖安装失败回到空闲后的通知。 [错误通知组件](../rust/ui/notification-card.slint) · [视觉夹具](../rust/visual/fixtures.json) |
| Linux 首页公告底色 | 首页根据公告类型使用旧版 Semi 2.88.3 的警告、成功和危险底色。用原版公告 DOM 的计算颜色对照原生截图。浅色三种对应色完全一致，深色合成后每个色道的差异最多为 1。普通信息和无公告截图逐像素一致。45 个夹具在 100% 和 125% 下生成 90 张截图，之前的 86 张全部逐像素一致，新增四张警告公告截图。 [首页组件](../rust/ui/pages.slint) · [视觉夹具](../rust/visual/fixtures.json) |
| Rust 构建与代码检查 | Debian 上构建 x86_64 原生可执行文件，通过命令入口验证、rustfmt 和 Clippy 全目标严格检查。在隔离的 Xvfb 中运行 `--fixture`，并用回环 API 打开实际更新弹窗。截图确认两次 Tab 后按 Enter 会关闭弹窗，点击原生关闭控件后进程正常退出。检查产物的动态库列表未发现 Chromium、Electron、WebView 或 WebKit。 |
| Linux 夹具离线标题跳转 | 前一轮 `winit-software` 构建 `eeee115e…` 在隔离 Xvfb 以 `--fixture` 运行。搜索「审核结果」后用回车或鼠标打开标题，阅读区逐像素一致。加入全角引号后结果相同，无 IPv4 或 IPv6 连接，退出码为 0。 |
| Linux 系统文档回退 | `winit-software` 发布构建 `44c16d0d…` 在缺少 WebKitGTK 的环境中正常启动。实际点击侧栏以及设置里的文档入口，各向系统浏览器打开器的测试替身传入一次 `https://docs.hotpe.top/`，主窗口留在原页面，两次辅助进程退出后均被回收。`e2ee9d78…` 另实测实际 `xdg-open` 通过隔离的桌面 HTTPS 默认关联准确分派一次官网地址，辅助命令拒绝额外 URL 参数。 [Linux 窗口](../rust/src/docs_window/linux.rs) |
| Linux 系统 WebKitGTK 实测 | 使用 Debian 签名软件包提供的 GTK3 和 WebKitGTK 4.1（2.54.0），在隔离的 Xvfb 显示器运行 `winit-software` 构建 `3a5b9e90…`。侧栏及设置入口在 WebKitGTK 实际渲染官方文档首页。点击「开始阅读」时同一窗口渲染导览页，随后通过窗口关闭事件退出，退出码为 0。 [Linux 窗口](../rust/src/docs_window/linux.rs) |
| Linux 文档新窗口链接 | `e2ee9d78…` 实测点击官网「查看仓库」时留在原页面，默认浏览器关联未收到请求。修复后 `69a43cf4…` 在真实 WebKitGTK 4.1 点击同一链接，通过真实 `xdg-open` 及隔离 HTTPS 关联只传递一次 `https://github.com/VirtualHotBar/HotPEToolBox`。当前窗口仍显示首页，点击「开始阅读」会在原窗口进入导览。实际 WebKitGTK 的无网络本地夹具也覆盖定时弹窗、脚本弹窗、文件链接和站内锚点。WebKitGTK 4.0 使用模拟运行时覆盖信号。 [Linux 窗口](../rust/src/docs_window/linux.rs) · [网址校验](../rust/src/docs_window/fallback.rs) |
| Linux WebKitGTK 启动超时 | 首先加载本地 `about:blank` 确认 WebKitGTK 就绪，12 秒内无回调时打开默认浏览器。通过真实 GTK/Xvfb 和模拟 WebKit 的 9 项窗口夹具验证。无启动回调时约 12.13 秒只回退一次。用户关窗和就绪后的页面网络失败保留 WebView 会话的正常处理。 [启动探测](../rust/src/docs_window/linux.rs) |
| Linux WebKitGTK 就绪前进程退出 | 旧候选加载了真实 WebKitGTK 库却缺少伴随网络进程时，辅助进程异常退出，默认浏览器回退未触发。`winit-software` 构建 `3a5b9e90…` 的侧栏和设置入口在同一缺损环境重测，每个入口都只向默认浏览器测试替身传入一次官网地址，主页面保持原位。缺少 WebKitGTK 库时结果一致。父进程另给就绪前的辅助进程设 15 秒上限，以处理 GTK 探测开始前的卡住。Rust 进程测试与 GTK/Xvfb 夹具覆盖超时、正常关闭、就绪前后异常退出及子进程继承状态通道。 [文档启动器及测试](../rust/src/docs_window/mod.rs) |
| Rust 自动测试 | Debian 上的 `winit-software` 和 Skia CPU 分别通过 242 项测试。软件渲染版通过 `-D warnings` 的全目标 Clippy。覆盖原生鼠标和键盘、窗口角部命中、模块搜索和分类焦点、系统文档启动、浏览器回退与新窗口地址校验、文档夹具的排序和标题跳转、安装条件和结果提示、PE 卷标识及盘符复用、USB 最终布局与 UEFI 默认引导文件、OmniFs 清单解析和目标冲突、启动 API、当前与旧公告结构、gzip 解码、更新响应编码与续传保护、部分不可读的 ISO 缓存、PE 和 HPM 下载、同盘双卷同名任务、主动取消、关闭后续传、失败诊断、旧模块修改时间、便携配置兼容、客户端部署回退、系统卷设置、BCD 归属校验和卸载回退。 |
| Windows 目标静态检查 | 含最新 OmniFs 卷核对和进程作业的源码通过 x64 MSVC 核心全目标检查。该目标的严格 Clippy 在既有磁盘接口字符解码处报告 `chunks_exact_to_as_chunks`，单独排除这条样式告警后通过。上一轮 i686 MSVC `winit-software` 通过全目标离线检查，i686 GNU 软件界面完成链接。32 位便携发行包待验收，随包外部工具混有 x86 和 x64。默认 Skia CPU 发行物的 MSVC 链接待可用的 Microsoft CRT 和 Windows SDK 导入库。 |
| Windows 图标和清单 | 在 Linux 用 LLVM 19 把项目资源编译进 x64 GUI PE 夹具。GNU x64 候选客户端用 MinGW 资源编译器链接同一份资源。两种产物的 PE 资源表均包含 9 张原版图标和 `requireAdministrator`、`PerMonitorV2` 清单。 |
| Windows PowerShell 语法与便携打包 | 用 PowerShell 解析磁盘清单及打包脚本。用 Linux 版 7-Zip 对含上述 PE 夹具和实际 Windows 工具的归档做完整性及解包检查，验证 SHA-256、目录结构、文件内容、数据排除及失败时保留旧包。正式客户端的归档和 Windows 打包待验证。 |
| Windows 发行物验收脚本 | 只读验证 x64 GUI PE、权限与 DPI 清单、原版图标、普通及延迟 DLL 导入、便携包结构和输入文件内容。先前通过带真实项目资源的合成 PE 与工具归档夹具，并拒绝 8 种错误样本。默认 MSVC 发行物待验收。 [使用方法](../rust/README.md#构建与运行) · [验证器](../rust/verify-release.py) |
| Windows x64 GNU 候选便携包 | Linux 交叉编译并完整链接两个 release EXE。使用 Linux 版 7-Zip 生成同布局归档，验收脚本通过 PE、归档完整性和 46 个必需文件的逐项字节核对。gzip 依赖新增的 7 份许可文件已与锁定的依赖源码核对。文档窗口和官方加载器随工具目录部署。WinPE 客体运行与桌面 Windows 工作流分别记录。 [构建与产物记录](#windows-gnu-候选构建) |
| Windows x64 候选在真实 WinPE 客体启动 | QEMU 10.0.13 TCG 通过 SeaBIOS 从 SHA-256 与官方发布一致的 HotPE ISO 启动，客体运行 Windows 版本 10.0.26100.5067。虚拟机只接入两张只读光盘，候选介质上的主程序 SHA-256 为 `28db8cc7…`。以 `--fixture` 打开原生首页与设置并正常返回命令行，随后从正常入口打开首页和「安装到 U 盘」，显示无设备的选择框。通过标题栏关闭后退出码为 0。工作目录位于客体 X 盘。实际 Windows 桌面、有设备的磁盘操作与 WebView2 继续单独验收。 [官方镜像](https://github.com/VirtualHotBar/HotPEToolBox/releases/tag/251018) |
| Windows x64 候选在 UEFI WinPE 的磁盘枚举 | QEMU 10.0.13 TCG 通过 OVMF 启动同一官方 HotPE ISO。当时的客户端候选 `28db8cc7…` 和 `9b276d82…` 均从独立的 512 MiB FAT32 工作盘正常启动。Windows DiskPart 只读清单识别 3 GiB 的虚拟可移动盘，显示为磁盘 1、卷 `F:`。同一客体的 Windows PowerShell 程序执行 `Get-Disk` 时未返回清单，退出码为 `-327680`。WMIC 直接查询存储命名空间的 `MSFT_Disk` 时报告没有注册类。客户端 U 盘页面仍显示「请插入U盘」，手动刷新显示磁盘清单读取失败和相同退出码 `0xfffb0000`。旧版随包的 `hdd.exe -mohong` 在同一客体把测试盘枚举为 USB，`CxDir.exe -mohong` 列出 FAT32 工作卷。定位到真实 WinPE 磁盘枚举退回，制作与还原因此未执行。QEMU 记录测试 U 盘的写入次数和字节均为 0。正常关窗后进程退出码为 0。 [旧版清单](../src/view/utils/disk/diskInfo.ts) · [磁盘清单入口](../rust/src/platform/windows/inventory.rs) |
| WinPE 原生磁盘只读探针 | 独立的 x64 探针已在同一客体通过 SetupAPI 和 Windows 存储 IOCTL 读取两块磁盘的设备接口、即插即用实例、序列号、总线、容量和分区布局。磁盘 1 的 USB 总线、`HPQAREMOVABLE01`、3,221,225,472 字节及在线状态与测试配置相符。该设备首条布局记录从偏移 0 起覆盖整盘，DiskPart 的卷文件系统显示 RAW。探针核对的字段随后纳入客户端原生磁盘枚举。原生磁盘身份也需要启动来源证据才能授权写盘。该光盘启动客体的 `bcdedit /enum {bootmgr} /v` 无法打开默认 BCD 存储，系统 PE 写入及卸载继续在完整 Windows 环境验收。 [SetupAPI 磁盘接口](https://learn.microsoft.com/en-us/windows-hardware/drivers/install/guid-devinterface-disk) · [磁盘查询](https://learn.microsoft.com/en-us/windows/win32/api/winioctl/ni-winioctl-ioctl_disk_get_drive_layout_ex) |
| WinPE 原生磁盘枚举回退 | 候选 `ced6574c…` 在同一 UEFI WinPE 客体从正常入口启动。Windows Storage 清单不可用时，客户端通过 SetupAPI 与 Win32 查询识别 3 GiB 的测试盘及 384 MiB FAT32 测试盘，按分区范围和卷 GUID 找到后者的 `G:` 盘符。实际刷新、切换、拔插第二块测试盘后重新枚举均可用。装有旧 `HotPE/confi.ini` 与 `HotPEModule` 的只读测试盘被识别为已安装。安装、免格更新和还原的禁用按钮均实测未打开确认框，两块测试盘的 QEMU 写入次数均为 0，FAT32 测试镜像的 SHA-256 保持一致，关窗退出 0。 `wpeutil UpdateBootInfo` 只报告从光驱载入 RAM 镜像，未报告源盘符。该光盘客体的原生回退仍提供只读清单。 [清单分派与写入校验](../rust/src/platform/windows/inventory.rs) · [磁盘](../rust/src/platform/windows/inventory/native_disks.rs) · [卷](../rust/src/platform/windows/inventory/native_volumes.rs) |
| WinPE 原生磁盘与卷单元测试 | x64 GNU 测试程序 `03f04f74…` 从当前生产模块编译，在同一官方 HotPE 客体直接执行 7 项测试并退出 0。覆盖设备缺失错误、描述符序列号、GPT 类型和分区 GUID、整盘偏移 0 的伪分区、卷与分区精确匹配、挂载路径边界和卷 GUID 格式。 [Windows 磁盘测试](../rust/src/platform/windows/inventory/native_disks.rs) · [Windows 卷测试](../rust/src/platform/windows/inventory/native_volumes.rs) |
| 原生卷关联的换盘校验 | 卷关联前后分别读取物理磁盘清单。两次观察的硬件或分区元数据有差异时拒绝发布结果。Linux 回归覆盖盘号、盘路径、即插即用标识和分区范围相同而硬件序列号改变的情形，以及稳定清单保留卷 GUID 和盘符的情形。 [实现及回归](../rust/src/platform/windows/inventory.rs) |
| UEFI WinPE 的固件启动证据 | 光盘启动的官方 HotPE 客体真实读取 UEFI `BootCurrent=0001` 和对应启动项，设备路径经过 PCI 到 ATAPI 次通道、主设备、LUN 0。WinPE 同时报告 `Ramdisk:OpticalDrive`、`SystemBootDevice=ramdisk(0)`，没有源盘符。Windows 内核返回的启动项 GUID 可在原版光盘 EFI BCD 中找到。该组证据用于后续比对 Windows 光驱设备与固件拓扑，光盘启动时原生回退仍提供只读清单。 [UEFI 启动管理器](https://uefi.org/specs/UEFI/2.10/03_Boot_Manager.html) · [WinPE 启动信息](https://learn.microsoft.com/en-us/windows-hardware/manufacture/desktop/wpeutil-command-line-options#updatebootinfo) |
| UEFI WinPE 从只读 USB 启动 | 单独在 QEMU 和 OVMF 中从只读 FAT32 USB 夹具引导。夹具的 18 个文件与官方 HotPE ISO 逐一比对，`Boot.wim` 原样保留 670,543,552 字节。实际启动到 Windows 10.0.26100.5067，`wpeutil UpdateBootInfo` 报告 `Ramdisk:SourceIdentified`，源盘符为只读 USB 的 `C:\` 卷。固件探针读取当前启动项，路径经过 PCI 设备 3、功能 0 与 USB 端口 0、接口 0。独立的 Windows PnP 探针将该启动盘的 `C:\` 卷范围和序列号 `HPQABOOT01` 关联至 `PCIROOT(0)#PCI(0300)#USBROOT(0)#USB(1)`。固件和 Windows 在该客体上对应同一个物理 USB 端口。这项核验已接入直连 UEFI USB 启动场景的写入授权。 [官方镜像](https://github.com/VirtualHotBar/HotPEToolBox/releases/tag/251018) · [启动信息](https://learn.microsoft.com/en-us/windows-hardware/manufacture/desktop/wpeutil-command-line-options#updatebootinfo) |
| WinPE 启动盘保护标记 | 原生枚举读取 WinPE 已生成的启动类型、启动源盘符和 RAM 盘标记。系统报告已识别启动源时，按实时挂载点、卷 GUID 和磁盘唯一性将该来源标记为系统盘。候选 `c792911d…` 从 U 盘启动的真实 WinPE 客体正常打开，目标列表排除了 704 MiB 的 `C:\` 启动盘，同时仍显示三个独立测试设备。Linux 回归覆盖稳定映射、过期盘符及重复卷 GUID。原生回退的磁盘写入继续受启动来源核验保护。 [保护实现与回归](../rust/src/platform/windows/inventory.rs) |
| 直连 UEFI USB 启动的 WinPE 写入授权 | 原生路径以 UEFI 当前启动项、同一磁盘接口的 Windows PnP 路径和 WinPE 启动卷独立关联。启用操作前再次核对启动证据和磁盘清单，启动盘及其同一 USB 分支保持受保护。程序、工具、镜像和任务路径必须解析到另一个可独立识别的卷，或经系统启动设备和卷 GUID 证实的 RAM 盘。WinPE 实测 `X:\` 的盘类型为固定盘，但 Windows RAM 设备名包含与其卷一致的 GUID。Linux 回归拒绝固件与挂载源矛盾、重复物理路径和盘号不变的设备替换。 [启动项](../rust/src/platform/windows/inventory/uefi_usb.rs) · [PnP 路径](../rust/src/platform/windows/inventory/native_routes.rs) · [写入校验](../rust/src/platform/windows/inventory.rs) |
| WinPE 客户端新制 U 盘的真实写入与引导故障 | 候选 `b02b5adb…` 通过正常界面确认并写入独立 QEMU 磁盘 1（`HPQATARGET01`）。只读启动盘、输入盘及独立对照磁盘的 QEMU 写入计数无增长。冻结的目标读回中，数据卷为 exFAT，安装标记为 `260101`。活动 FAT32 分区为 MBR `0xEF`，六个引导文件的 SHA-256 均匹配所用夹具。BOOTICE 的 USB-HDD+ MBR 改写把数据分区移动到表项 4，两个分区的范围保持不变。实际执行 FAT32 PBR 写入时，BOOTICE 报「拒绝访问」，关闭错误框后程序却显示成功。主备 FAT32 引导代码与独立 DiskPart 对照一致，夹具本身也不含可启动载荷。此轮证据仅通过授权、分区与文件写入，制作完成和双固件启动仍待复验。 [U 盘制作与 BOOTICE 调用](../rust/src/platform/windows/usb.rs) |
| FAT32 PBR 写入和读回修正 | 有可信的 Windows 系统 Bootsect 时，使用 `/nt60` 和已核对的单一 EFI 盘符。工具缺失时沿用 BOOTICE。写入后重新核对卷 GUID 和物理区间，读取 FAT32 主引导扇区、主扇区的备份及保留区第 12 相对扇区的引导代码续段。Linux 回归覆盖错误盘范围、主备不一致、续段损坏和仅含 BOOTMGR 字样的无效模板。当前 Legacy 验证接受已读回的 Windows 26100 FAT32 模板与 512 字节逻辑扇区。其他引导模板和 4Kn 介质的实际支持仍待验收。 [写入](../rust/src/platform/windows/usb.rs) · [扇区读回](../rust/src/platform/windows/usb_boot.rs) |
| WinPE 客户端免格更新 | 候选 `f6ac6fde…` 从正常界面在同一独立虚拟 U 盘执行免格更新。离线读回确认原 exFAT 数据分区范围、活动 EFI 分区范围、MBR 启动代码和封闭后的 `0xEF` 类型保持一致。EFI 的六个文件均匹配第二份夹具，数据卷的版本为 `260102`，原普通文件与禁用的 `.HPM.off` 模块均逐字节保留。最终镜像的 FAT32 主扇区、备份和实际续段也与 Windows 26100 模板匹配。此记录使用不可引导的文件传输夹具。 [免格更新](../rust/src/platform/windows/usb.rs) |
| WinPE 客户端还原 U 盘 | 候选 `f6ac6fde…` 在正常界面显示磁盘 1 的还原警告，确认后显示还原成功。独立读回最终仅有一个非活动 MBR `0x07` exFAT 主分区。安装标记、普通文件和禁用模块已清除，启动盘的 SHA-256 保持一致。 [还原](../rust/src/platform/windows/usb.rs) |
| 官方镜像的 WinPE 客户端制作 | 候选 `a6ec7ae1…` 从正常界面在隔离 QEMU 磁盘 2（`HPQAAUTHTARGET01`）完成制作并退出 0。缓存仅有 SHA-256 与官方发布一致的 HotPE `251018` 完整 ISO。只读启动盘的 QEMU 写入计数保持为 0。关机后读取虚拟盘，QCOW2 检查通过，数据分区为非活动 exFAT，EFI 为活动 MBR `0xEF` FAT32。EFI 内 8 个文件逐一通过 SHA-256 核对，其中 `Boot.wim` 为 670,543,552 字节。数据卷的 17 个官方文件也逐一匹配，含 3 个中文文件名。安装标记记录 `251018` 和 `UDisk`，FAT32 主扇区、备份和第 12 相对扇区的引导代码与已验证模板匹配。 [U 盘制作](../rust/src/platform/windows/usb.rs) · [官方镜像](https://github.com/VirtualHotBar/HotPEToolBox/releases/tag/251018) |
| 客户端成品盘的 UEFI 启动 | 独立的 QEMU OVMF 客体仅挂载上述 3 GiB 成品盘作为只读 USB 介质。实际进入 HotPE 桌面并运行命令行，Windows 版本为 `10.0.26100.5067`。`wpeutil UpdateBootInfo` 执行后读回 `PEFirmwareType=0x2` 和 RAM 镜像源 `D:\`。测试期间成品盘写入计数为 0，测试前后 QCOW2 的 SHA-256 一致。 |
| 同一成品盘的 Legacy BIOS 启动 | 关闭 UEFI 客体后，把同一张未修改的成品盘作为唯一的只读 USB 介质挂入独立的 QEMU SeaBIOS 客体。实际进入 HotPE 桌面并运行命令行，Windows 版本同为 `10.0.26100.5067`。`wpeutil UpdateBootInfo` 执行后读回 `PEFirmwareType=0x1` 和 RAM 镜像源 `C:\`。成品盘写入计数为 0，两种启动结束后 QCOW2 的 SHA-256 仍为 `b50afafbe91b85ecc5ac9b0553ca9cc871c298ec082ce0273dedfcbd63fe1932`。 |
| 实际 BCDEdit 的离线副本 | 在官方 WinPE 中把只读启动 USB 上原版 EFI BCD 复制到 RAM 盘，`fc /b` 核对相同。BCDEdit 每次显式指定该 RAM 盘副本，读取默认项及启动菜单，随后把等待时间从 3 秒改为 14 秒再恢复到 3 秒，两次均读回预期值。此证据覆盖真实工具和本地化输出。客户端对桌面 Windows 默认 BCD 存储的事务及重启继续分开验收。 [超时写入与回归](../rust/src/platform/windows/system.rs) |
| WinPE 离线 BCD 的完整条目事务 | 官方 AMD64 WinPE 的系统 `bcdedit.exe` 在明确指定的 X: RAM 副本中创建 HotPE UEFI 加载器与 SDI 选项，逐项读回指向 C: 的 WIM `device`、`osdevice`、加载器路径及 SDI 分区。原默认项保留，HotPE 加在显示顺序末尾。验证超时 3 秒和 9 秒后删除新条目并恢复原超时。最终全量清单及启动管理器清单均与变更前逐字节一致，启动盘和输入盘零写入。此项验收实际 BCDEdit 的离线事务，桌面默认存储和固件启动另行验收。 [系统 BCD 操作](../rust/src/platform/windows/system.rs) |
| 真实 WinPE 的 DiskPart 分区子流程 | 另接仅供分区实验的 3 GiB QEMU 磁盘，用原生存储查询独立确认 Windows 磁盘号 3、USB 总线和序列号 `HPQASCRIPT03`。独立调用客户端使用的分区命令序列，DiskPart 返回 0。离线检查 QCOW2 无错误，MBR 第 1 分区为 2,045 MiB、`0x07` exFAT、非活动，第 2 分区为 1,024 MiB、`0x0C` FAT32、活动。写入前后核对原 3 GiB 测试盘仍为零写入。在 USB 启动的独立 WinPE 客体继承该盘的副本，重新核对相同设备序列号及分区范围，通过 DiskPart 移除 EFI 临时盘符、切换到 `0xEF`，并在另一覆盖层上还原。两次调用均退出 0。离线读回确认封闭后的 FAT32 分区仍为活动，还原后的磁盘只有一个非活动 `0x07` exFAT 主分区。启动盘、原测试 U 盘和工作盘的 QEMU 写入计数均为 0，只读启动盘的 SHA-256 相同。以上为 DiskPart 子流程，客户端完整制作、免格更新、还原、BOOTICE 引导仍继续验收。 [分区脚本生成](../rust/src/platform/windows/usb.rs#L1396) |
| Windows x64 GUI 兼容测试 | 在隔离的 Debian Wine 10.0 中，以 `--fixture` 启动 GNU 候选版。软件渲染器实际显示 900×640 首页，缺少系统表情字体时仍显示彩色字形，能点击进入原生文档并正常关闭，进程退出码为 0。真实 Windows 的启动、系统对话框、权限提升和磁盘流程待实测。 |
| Windows x64 文档回退兼容测试 | 隔离 Wine 10.0 实际运行 GNU 辅助程序 `8d53005f…`。带官方加载器但无 Evergreen Runtime 时，跟踪确认 DLL 已加载。移除加载器后重跑。两种情况均退出 0，沙箱内模拟的 HTTPS 处理程序各收到一次 `https://docs.hotpe.top/`。真实 Windows 上的 WebView2 窗口、系统默认浏览器和桌面 Shell 身份待实测。 [文档程序](../rust/src/docs_main.rs) |
| Windows 原生 Shell 文档回退兼容复验 | 隔离 Wine 10.0 运行 GNU 文档助手 `8f19a66d…`。禁用 Wine 的外部浏览器适配，系统 HTTPS 关联指向测试登记器。带官方 Loader 但无 Evergreen 与移除 Loader 两种情况下，助手均退出 0，登记器各收到且只收到一次 `https://docs.hotpe.top/`。加载跟踪分别核对了 Loader 在位和缺失的情形，并记录了登记器进程启动。 [Windows 回退](../rust/src/docs_window/fallback.rs) |
| WinPE 文档默认浏览器交接检查 | 此前的 x64 文档查看器 `8f19a66d…` 使用系统 Shell 回退。在官方 HotPE 251018 WinPE 中，默认 HTTPS 关联原本不存在。为隔离试验设置登记器后，Shell 可查询其关联命令，但文档查看器退出后未产生登记器记录。独立 `ShellExecuteExW` 探针向同一 Shell 请求 `https://docs.hotpe.top/`，系统返回 1155，未启动接收进程。本例保留为未通过的交接验证，完整 Windows 桌面上的默认浏览器和 WebView2 仍待实测。 [Windows 回退](../rust/src/docs_window/fallback.rs) |
| Windows 文档回退错误读回 | x64 助手 `8fd4ef5a…` 通过 `ShellExecuteExW` 直接请求默认浏览器。在官方 AMD64 WinPE 移除测试副本的 Loader 后强制回退，系统没有 HTTPS 默认关联。助手显示 Loader 错误 126 与 Shell 错误 1155，关闭提示后退出 1。同一助手在隔离 Wine 10.0 的有效 HTTPS 测试关联下复验，官方 Loader 在位或缺失时均退出 0，测试登记器各收到一次准确 URL。完整 Windows 桌面的浏览器和 WebView2 仍待实测。 [Windows 回退](../rust/src/docs_window/fallback.rs) |
| Windows x64 文档入口兼容测试 | 隔离 Wine 10.0 正常启动 GNU 候选 `ae2582a4…`，随包文档程序和官方加载器均在位。点击侧栏「文档」及设置页「关于」中的「HotPE 文档」，模拟 HTTPS 处理程序各收到一次 `https://docs.hotpe.top/`。主窗口保持原页面，通过标题栏按钮正常关闭，配置逐字节一致。两次回退均由主程序发起。真实 Windows 上 Explorer 启动文档程序和桌面用户权限待实测。 [文档启动器](../rust/src/docs_window/windows_launcher.rs) |
| Windows x64 文档新窗口链接 | WebView2 使用 `NewWindowRequested` 回调截获新窗口，依照用户手势标志及 HTTP(S) 地址校验交给系统默认浏览器。回调在 STA 线程读取并释放 COM 字符串，浏览器启动在单独线程处理，普通文档导航留在 WebView。MSVC x64 已通过编译检查。真实 WebView2 中点击链接及阻挡脚本弹窗待实测。 [Windows 窗口](../rust/src/docs_window/windows.rs) · [WebView2 事件参数](https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/icorewebview2newwindowrequestedeventargs) |
| Windows x64 JPG 对话框兼容测试 | 隔离 Wine 10.0 中使用 GNU 候选 `096cb0ed…` 的 `--fixture` 打开生成的双色 JPG。在实际打开对话框测试 Tab 和 Esc，重新打开后选择文件，确认左右色块随左转变为上下排列。在实际保存对话框确认 Esc 不生成文件，再另存到测试目录，导出与源图逐字节一致。Wine 文件类型筛选标签的中文显示为方框，真实 Windows 的对话框与字体待实测。 |
| Windows x64 ISO 导出兼容测试 | 在隔离 Wine 10.0 正常启动 GNU 候选 `f0d57163…`，识别缓存中的 ISO9660 镜像。实际保存对话框的两次 Esc 均保留缓存并退出保存。输入相对文件名后导出到隔离桌面，45,056 字节与源 ISO 完全一致。导出完成首次截图后，通知在 8.8 秒时仍可见，10.6 秒时已消失。应用正常退出。真实 Windows 的文件对话框仍待实测。 |
| Windows x64 暂存自更新兼容测试 | 在隔离 Wine 10.0 用 GNU 候选 `6678c596…` 执行本地暂存更新。成功场景等旧 Windows 进程退出后替换程序，备份旧版，重启并消费更新标记。失败场景的测试程序退出 37，并重建暂存工具目录。更新器报告失败，恢复并重新启动旧版，保留暂存夹具并将失败的工具放入独立恢复目录。两种场景均按哈希核对配置、镜像和客户端缓存及用户文件。旧版和新版的原生关闭均通过。真实 Windows 上的 HTTPS 下载、完整更新链路和重启待实测。 |
| Windows x64 实际候选包更新兼容测试 | 隔离 Wine 10.0 中，调用当时源码的 `prepare_update`，用随包 Windows 7-Zip 列出并解压实际候选归档 `5c0c4d84…`。由暂存的原更新器等待旧版 `fcc18d90…` 关闭，再替换文件并启动新版 `acc195b4…`。备份核对原主程序及旧工具。新进程显示升级完成并退出 0。739 个暂存与安装文件均与独立解包的 SHA-256 清单一致，配置、ISO、客户端缓存、HPM 部分下载和用户笔记保持原字节。Windows 实机的 HTTPS 下载及更新仍待验收。 [更新实现](../rust/src/online/update.rs) |
| Windows x64 HTTPS 更新链路兼容测试 | 在隔离 Wine 10.0 正常启动 `acc195b4…`，从回环 TLS 1.2 服务读取清单。在临时证书存储加入测试 CA 并预缓存有效 CRL，用原生更新弹窗确认，该轮候选归档 `5dc6f00b…` 下载一次，739 个安装文件核对后自动启动 `ce1ac10b…` 并显示更新完成。旧程序已备份，配置和缓存保持原字节。真实 Windows 的线上 HTTPS 更新链路待验收。 |
| Windows x64 带摘要的 HTTPS 更新兼容测试 | 候选 `e7ac5f8f…` 在隔离 Wine 10.0 使用官方 x64 aria2 1.35.0 测试工具，从 TLS 1.2 服务下载实际候选归档 `c14bf528…`。正确摘要场景完成同版测试部署及重启，739 个安装文件逐项核对，配置和缓存保持原字节。错误摘要场景显示「SHA-256 校验失败」，清理暂存文件，保留原客户端与配置。进程跟踪确认 aria2 使用相对下载目录且启用证书检查。候选归档仍含原 i686 aria2，在真实 Windows 上的执行待验收。 [官方 aria2 发布页](https://github.com/aria2/aria2/releases/tag/release-1.35.0) |
| Wine 证书校验对照 | 在新建的 Wine 证书库用同一组临时 CA、叶证书和有效 CRL 复测。服务端送出完整链时，缺少受信根和主机名不匹配均被拒绝，HTTP 请求数为零。仅送出叶证书时，Wine CryptoAPI 标出链不完整，SSL 策略仍返回成功，实际 Rust 请求复现相同行为。真实 Windows 上的证书校验待复测。 [TLS 客户端](../rust/src/online.rs) |
| 文档组件部署和回退 | 临时目录夹具覆盖从无文档助手的旧包升级，以及替换旧助手后新版启动失败。验证助手、加载器、微软许可和声明随新版一同就位。失败时恢复旧工具和许可，拒绝的完整文件回到暂存目录。配置、PE、HPM 和客户端缓存及其他用户文件保持原字节。真实 Windows 上文档窗口运行时的文件占用待实测。 [更新夹具](../rust/src/online/update.rs) |
| Windows x64 HPM 属性兼容测试 | 用 GNU 目标编译 Rust 测试，在隔离 Wine 10.0 中运行 `local::tests::enabling_and_disabling_keeps_user_module_attributes`。验证临时目录内模块启用、禁用和还原时保留隐藏、系统属性。在 Windows 实机的文件系统上仍需复测。 [测试夹具](../rust/src/local/tests.rs) |
| Windows x64 HPM 下载与管理兼容测试 | 候选 `bed9f74d…` 在隔离 Wine 10.0 中通过只读清单夹具识别临时 `H:` 卷，用官方 x64 aria2 1.35.0 完成回环下载测试。首次关窗保留 2,097,152 字节暂存数据和实际续传记录。重启后客户端发出非零 Range 请求，安装的 4,340,000 字节与源数据哈希一致。另一次主动取消清理自己的暂存文件，保留另一任务的缓存及已安装模块。启用、禁用和删除使用原生模块管理页，旧安装标记和配置字节保持一致。随包 i686 下载器及真实 Windows 存储枚举待验收。 |
| Windows x64 系统 PE 安装、更新和卸载兼容测试 | GNU 候选 `e4292728…` 在无块设备的隔离 Wine 10.0 环境中，使用随包 Windows 7-Zip 解包，在临时系统卷核对 WIM 和 SDI 的文件哈希。Legacy 固件和 BCD 由测试替身提供，逐项验证 56 次调用的参数、次序和读回分支。错误 SDI 分区触发回退，原文件逐字节恢复。重试成功使用 260102 镜像，保留同名暂存文件，迁移旧模块并保留禁用状态与壁纸。设置页用 Shift+↑ 将等待时间从 9 秒改为 19 秒并保存。卸载只移除 HotPE 目录，保留用户测试文件。真实 Windows 的 BCD、UEFI、写盘和启动待实测。 [安装与回退](../rust/src/platform/windows/system.rs) |
| Windows x64 U 盘制作、免格更新和还原兼容测试 | GNU 候选 `bfb54043…` 在无块设备的隔离 Wine 10.0 环境中使用随包 Windows 7-Zip，将两份合成镜像解包到映射的临时数据与 EFI 目录。测试替身逐项核对 16 次 DiskPart 或 BOOTICE 调用的命令、顺序、目标与读回布局。注入 PBR 失败后二者文件逐字节一致，重试成功并保留旧模块、禁用状态、壁纸和普通文件。还原通过映射的卷 GUID 读取安装标记，并核对模拟的单分区 exFAT 结果。实际分区、引导扇区写入和固件启动仍待 Windows 实测。 [U 盘操作](../rust/src/platform/windows/usb.rs) |
| Windows x64 旧版 U 盘工具回退兼容测试 | GNU 候选 `ae2582a4…` 在无块设备的隔离 Wine 10.0 中完成制作、两种故障回退、免格更新及还原。DiskPart、FBinst、PartAssist、PECMD 和 BOOTICE 由严格测试替身接收，正常还原全程核对 36 次调用。原生复制遇到只读 EFI 目录时，验证 PartAssist 收到完整暂存载荷并逐文件读回。注入旧模块冲突后，数据和 EFI 文件恢复原字节，托管文件及目录的修改时间也恢复。将分配的盘符改绑另一卷时，35 次调用后停在 PECMD 格式化之前，另一卷的测试文件字节一致。供应商工具及分区写入待 Windows 实测。 [制作、回退与还原](../rust/src/platform/windows/usb.rs) |
| Windows x64 U 盘数据回退的文件属性 | 对当轮 USB 数据回退源码做 Windows GNU 专项编译，在隔离 Wine 10.0 的临时目录复现旧实现丢失修改时间。修复后读回同一字节、原文件和目录修改时间、只读与存档文件、隐藏与存档文件及隐藏与系统目录。实际 Windows 文件系统仍待实测。 [回退实现](../rust/src/platform/windows/usb.rs) |
| Windows x64 无盘符 GPT EFI 免格更新兼容测试 | GNU 候选 `28db8cc7…` 在无块设备的隔离 Wine 10.0 中运行。DiskPart 替身模拟盘符分配失败、格式化后同一分区获得新卷 GUID，以及恢复 ESP 类型，核对 4 次调用。随包 Windows 7-Zip 实际解包，新 EFI 卷的引导文件通过哈希核对，原数据和壁纸保留。另一次格式化后替换 GPT 分区 GUID，客户端在第 3 次调用后停止，逐字节保留原 EFI 备份。真实 Windows 分区读回、写入和引导待实测。 [无盘符更新](../rust/src/platform/windows/usb.rs) |
| Windows x64 刷新失败及配置编辑兼容测试 | 在隔离 Wine 10.0 中正常启动 GNU 候选 `6678c596…`。在 U 盘页连续刷新两次，清单读取失败后均释放交互锁且保持设备列表为空。运行日志同时记录启动和两次刷新错误。设置页实际打开记事本，使用含空格的便携路径，记事本打开指定配置并正常关闭，原配置哈希未变。成功的 Windows 磁盘枚举及热插拔待实测。 [刷新错误分派](../rust/src/controller.rs) |
| Windows x64 文档和模块搜索兼容测试 | 在隔离 Wine 10.0 运行候选 `d2478c57…`，实际点击进入无侧栏的文档主页。输入 `ZIP` 保留当前页面，Enter 进入模块搜索并只显示 `7-Zip`。点击清除后恢复占位文字，结果区域逐像素不变。返回首页并关闭窗口，退出码为 0。使用本地固定目录数据，真实 Windows 仍待实测。 [搜索模型](../rust/src/controller/view.rs) |
| Windows x64 旧便携数据兼容测试 | 隔离 Wine 10.0 正常启动候选 `27d30637…`，识别旧便携目录中的 `HotPE.240101.ISO`。原生对话框使用原文件名，按 Esc 后缓存哈希一致。保存浅色主题时保留了外部编辑的地址、下载线程、引导等待及扩展字段。再次外部编辑后用窗口按钮关闭，配置原始字节保留，退出码为 0。Wine 的文件类型标签出现方框，真实 Windows 对话框待验收。 [配置合并](../rust/src/local.rs) · [旧镜像识别](../rust/src/local/media.rs) |
| Windows x64 标题栏剪贴板兼容测试 | 隔离 Wine 10.0 启动候选 `c78b9da7…`，用 `Shift+Insert` 粘贴 `归档-Aβ`，用 `Ctrl+Insert` 复制部分选区，用 `Shift+Delete` 剪切相同选区。常用 Ctrl 快捷键、撤销和重做、正反 Tab 顺序及搜索框失焦后的行为通过。真实 Windows 剪贴板待实测。 [标题栏组件](../rust/ui/main.slint) |
| Windows x64 侧栏焦点兼容测试 | 隔离 Wine 10.0 对候选 `a514fca2…` 验证展开侧栏的「安装到 U 盘 → 生成 ISO 镜像」及折叠侧栏的「文档 → 设置」。点击后键入保留标题栏查询，Tab 移到对应入口，Enter 打开的页面与直接点击的内容区逐像素一致。真实 Windows 焦点待实测。 [侧栏控件](../rust/ui/shell-controls.slint) |
| Windows x64 UTF-16 配置兼容测试 | 隔离 Wine 10.0 启动候选 `b63ce183…`，从 UTF-16LE 测试配置读取深色主题，经原生设置页改为浅色。保存后保留 BOM、Unicode 字符、下载线程、引导等待及未知 JSON 字段。关闭窗口时退出码为 0，关闭后的配置与保存完成时逐字节一致。真实 Windows 的记事本往返待实测。 [配置实现](../rust/src/local.rs) |
| 全路由 Linux 快照 | 在 100% 和 125% 下重渲染 41 个原生状态的 82 张 PNG，本轮全部与上一轮逐像素一致。上一轮的 4 张变化仅限多安装弹窗初始聚焦的选择框。旧 React 与新 Slint 有 19 组主要页面对照，文档主页另有固定版本 VitePress 对照。已人工查看主要页面，Linux 字体、表情、焦点描边和 Markdown 列表间距仍有可见差异。 |
| Windows 启动、磁盘、BCD、自更新 | 待记录系统版本、架构、固件、介质类型和实测结果。 |
| Windows 只读证据采集 | PowerShell 本地模拟验证发布文件哈希、缺件标记、指定磁盘筛选、`0x07` 与 `0xEF` 的分区字段、BCD 枚举参数和部分命令不可用时的输出。真实 Windows 上的采集仍待执行。 [采集脚本](../rust/capture-windows-evidence.ps1) |


## 对照修复

| 旧版路径 | 修复及证据 |
| --- | --- |
| 首页启动和 PE 镜像下载 | 磁盘和缓存扫描完成后显示「检查更新」，等到首次在线检查返回才进入首页。初次请求发生连接错误或超时时显示提示，用户可直接使用本地功能。Linux 回环 API 测试延迟更新响应，验证首页不会提前开放，再通过无服务的回环端口验证离线提示、旧 ISO 字节保留和原生文档导航。磁盘刷新失败时清空旧介质选择。Linux 集成测试通过受控的 aria2 替代进程验证导航锁、进度、有效 ISO 入库和首页状态更新。 [界面控制器](../rust/src/controller.rs) · [启动与下载测试](../rust/src/controller/integration_tests.rs) |
| 客户端更新 | 确认弹窗恢复版本与 ID、原生 Markdown 日志、发布日期及大小。客户端包按版本隔离，更新会等待前台模块下载结束。解包前复制并检查同一份归档，先备份、最后替换主程序，失败时恢复旧程序。首次进入首页时消费升级标记并显示 30 秒完成提示，Linux 回环 API 测试已覆盖。真实 Windows 更新和重启仍需验证。 [旧版弹窗](../src/view/page/home.tsx) · [更新实现](../rust/src/online/update.rs) |
| 更新弹窗的鼠标取消 | 恢复旧版 Semi 更新确认框的遮罩取消行为。Slint 指针回归验证点击弹窗内留白时保持打开，点击遮罩只提交一次取消。弹窗内键盘焦点顺序与取消路径一同覆盖。隔离 Wine 中用候选 `ce1ac10b…` 打开真实更新确认框，复测两种点击，服务器未收到归档请求。 [弹窗实现](../rust/ui/main.slint) · [原生交互测试](../rust/src/controller/integration_tests.rs) |
| Electron 便携版迁移 | 旧版更新脚本会删除 `resources/config.json`。迁移到 Rust 时解压到新目录，复制旧便携目录的配置、`resources/files/` 及未完成模块下载所在的 `resources/temp/hpm/`，并保留旧目录。原生自更新校验架构，遇到旧 Electron 包时报告需要原生更新包。 [迁移步骤](../rust/README.md#构建与运行) · [旧版更新脚本](../resources/tools/update/update.bat) |
| 客户端更新的 PE 文件检查 | 原先仅读取 PE 签名和架构，同架构 DLL 及截断头也能通过。解包预检与替换前现在共同检查可执行标志、DLL 标志和 PE 可选头长度。Rust 夹具拒绝 DLL 和截断头，实际 x64 GNU 客户端符合检查。 [更新实现及夹具](../rust/src/online/update.rs) |
| 同版本更新包重试 | 原先确定包无效后，再次下载会命中同一缓存。现在确认格式或内容不合格后，核对仍与检查副本字节一致的缓存，并移到独立目录保留。再次确认同版本更新可重新下载。夹具覆盖同大小同时间戳的已修正文件、手工归档、指向外部的目录别名及 7-Zip 工具故障，保留这些文件。候选 `ce1ac10b…` 在隔离 Wine 中通过 HTTPS 接收无效测试包，保留原字节并腾出缓存位置。程序继续运行，配置与主程序哈希保持一致。 [缓存处理与回归测试](../rust/src/online/update.rs) |
| 客户端更新的部署提示和路径 | 下载完成后显示 100% 和「正在部署更新，请等待软件重启」，等待解包期间继续锁定导航。便携目录校验使用规范化路径，修正直接比较普通盘符路径与 `\\?\` 规范路径时拒绝同一目录的问题。Windows Rust 探针在 Wine 中复现该路径差异。Linux 回归覆盖目录别名、部署提示、解包失败后的解锁和诊断。 [界面控制器](../rust/src/controller.rs) · [回归测试](../rust/src/controller/integration_tests.rs) |
| aria2 下载目录 | 官方 aria2 1.35.0 x64 在 Wine 接受普通 Win32 路径，收到 Windows 扩展路径时报告无法创建目录。客户端将已解析的缓存目录设为 aria2 子进程的工作目录，通过相对路径保存数据。Rust 回归在带中文和空格的缓存目录验证续传暂存和最终发布。此调用共用于含摘要的客户端更新、PE 镜像和 HPM 下载。 [下载实现及回归](../rust/src/online/download.rs) |
| 更新工具目录回退 | 被替换的工具目录无法移回原暂存位置时，先迁到独立恢复目录，再恢复旧版工具。Linux 夹具在启动失败时重建暂存路径，验证上一版程序、工具、配置以及两份暂存数据均保留。 [更新回退测试](../rust/src/online/update.rs) |
| 首页下载与部署进度 | 恢复旧版的 4 px 绿色轨道和行内百分比布局。下载速率、体积及剩余时间使用紧凑布局，消除数字下载状态的 5 px 偏差。深浅主题的进度条在 100% 均覆盖第 393–396 像素行，在 125% 均覆盖第 492–495 像素行。请求、部署和空闲状态在修复前后逐像素一致。 [首页控件](../rust/ui/pages.slint) · [视觉夹具](../rust/visual/fixtures.json) |
| HPM 与设置 | 目录识别大写 .HPM.OFF。已发布成功的任务即使收到了稍晚的取消信号，仍反馈安装成功。启停和删除改为后台验证介质。壁纸恢复预览、缩放、旋转及 JPG 保存。Linux 测试用真实 Slint 指针和键盘事件验证打开预览、触发保存和按 Esc 关闭。Windows 文件属性保留已做静态检查，原生保存对话框和属性保留待 Windows 运行。 [模块文件处理](../rust/src/local/hpm.rs) · [壁纸预览](../rust/ui/wallpaper-preview.slint) |
| HPM 分类键盘操作 | 旧版 Semi 分类列表逐项响应 Tab 和 Shift＋Tab，以 2 px 描边显示键盘焦点，按 Enter 切换，空格保持当前分类。原生界面按同样顺序处理事件，分类数据不变时复用列表。Linux 原生像素回放覆盖 100% 和 125% 缩放；应用回归还验证收到下载进度后，Enter 仍切换到焦点所在分类。 [旧版分类](../src/view/page/hpm/hpmDl.tsx#L91) · [原生分类](../rust/ui/pages.slint) · [交互回归](../rust/src/controller/integration_tests.rs) |
| 免格更新清理提示 | 首次制作和免格更新均在校验成功后、关闭各自临时目录前发出一次「正在清理退出」。 [旧版清理阶段](../src/view/controller/Install/toUDisk.ts#L328) · [U 盘流程](../rust/src/platform/windows/usb.rs) |
| U 盘和系统升级 | Legacy 引导写入已验证且活动的 FAT32 卷，MBR 免格更新及回退会恢复 PBR，格式化前核对 HotPE 标记。按旧版规则清理仍启用的 HotPE 基础包，并纳入回退；以物理盘身份挡住同盘模块下载与写盘的竞争。使用 Rust 测试验证命令生成、分区识别、回退及盘身份，实际启动和写盘待 Windows 验收。 [U 盘实现](../rust/src/platform/windows/usb.rs) · [磁盘识别](../rust/src/platform/windows/inventory.rs) |
| U 盘还原归属与读回 | 还原使用同一次复核选定的物理盘和分区卷 GUID，先读该卷的 HotPE 标记，再生成 DiskPart 脚本。卷 GUID 缺失或冲突时停止。Linux 模拟盘符重新分配和仅有 AccessPaths 的旧清单，验证归属校验。完成后要求读回单个已挂载、未激活的 MBR `0x07` exFAT 主分区。夹具验证 EFI 类型、激活状态、错误分区号和文件系统均被拒绝。正常界面还原和离线读回已在独立 WinPE 测试盘覆盖，Windows 桌面换盘仍待实测。 [U 盘还原与测试](../rust/src/platform/windows/usb.rs) |
| 文档 | 原生帮助恢复上一篇、下一篇及编辑入口。短文档和翻页布局已截图对照，原生鼠标操作验证了双向翻页，旧网站的远程媒体和表单仍通过外部链接访问。 [文档视图](../rust/ui/pages.slint) · [文档数据](../rust/src/help.rs) |
| 文档入口 | 侧栏和关于页按旧版打开文档主页，离开后重新进入时重置到主页。站内根链接返回主页，主页默认隐藏文章侧栏，打开文章或使用帮助搜索后显示相应目录。固定版本 VitePress 对照覆盖标题、按钮和特性卡片。900×640 时两个按钮的绘制范围与旧版一致，800×600 在 125% 时按钮和卡片边缘相差 0–2 个物理像素，1024 宽度时均显示三列。Linux 在 100% 和 125% 下验证了鼠标、Enter、反向 Tab 和 Space。页头搜索、字体细节及正文排版仍有差异。 [旧版入口](../src/view/page/docs.tsx) · [原生主页](../rust/ui/pages.slint) · [界面测试](../rust/src/controller/integration_tests.rs) |
| 文档文章内锚点 | 原生阅读器按固定版 VitePress 的 93 个标题 ID 定位，保留完整文章及链接。Linux 在 100% 与 125% 下实际点击模块投稿的「感谢名单」，把「模块」标题滚动到视野内；Rust 测试覆盖重复链接、百分号解码、旧 API 标题别名和已缺失的 `#思路` 回到文章顶部。「在线查询审核结果」继续打开原站。 [标题表](../rust/help/anchors.tsv) · [站内链接](../rust/src/controller.rs) · [旧文档实例](../rust/help/content/devdoc/hpm_con.md) |
| 文档搜索与导航 | 输入新查询会高亮首项。上、下方向键可循环选择并滚动到高亮项，鼠标或 Enter 打开选中标题的锚点并清空查询。结果在原生侧栏显示标题和所属章节，清空后恢复普通目录。Linux 原生窗口在 100% 和 125% 下验证了鼠标和键盘。旧版在文档内用 Ctrl+K、Meta+K 或 `/` 打开搜索，用 Esc 关闭并保留草稿。原生侧栏的快捷键、弹层和词项高亮仍有差异。 [原生文档组件](../rust/ui/pages.slint) · [界面回归测试](../rust/src/controller/integration_tests.rs) |
| 离线文档搜索排序 | 使用固定版 VitePress 的 93 个标题与 750 个词项索引。Rust 按原字段权重执行前缀、模糊和多词匹配，按原顺序返回前 16 项。824 个固定查询逐条核对有序结果，另用 6,321 个开发对照查询覆盖词项前缀、错拼、重复词和标点。搜索命中「审核结果」时定位到离线标题。文章内审核表单链接仍打开原站。 [索引与生成方法](../rust/help/README.md) · [Rust 排序和测试](../rust/src/help/search.rs) |
| 文档目录和翻页 | 常驻目录与固定版 VitePress 的 29 项一致。全部 34 篇内置文章的上一篇和下一篇链接均逐项核对，GlowPE 是目录末页，四篇未列入目录的开发文档仍可搜索及通过链接打开。 [内置文档](../rust/src/help.rs) · [界面模型](../rust/src/controller/view.rs) |
| 首页公告 | 使用旧配置的 `notice.content`、`notice.type` 和 `notice.show` 保存公告状态。Linux 回归测试验证旧配置读取、离线启动显示、关闭后刷新及重启仍保持隐藏、内容变化时重新显示，以及额外字段保留。 [旧版公告](../src/view/controller/online/online.ts#L9) · [Rust 回归测试](../rust/src/controller/integration_tests.rs) |
| 首页长公告 | 新版按文字高度扩展公告并下移首页内容。Linux 在 100% 和 125% 核对长公告展开及关闭，短公告的前后截图逐像素一致。紧凑尺寸下同一段文字在旧版为四行、原生版为三行，均显示完整正文。 [视图](../rust/ui/pages.slint) · [视觉夹具](../rust/visual/fixtures.json) |
| 缺少 PE 更新日志 | 含 `body: null` 的 PE 发布项现在按空文本读取日志，首页可继续读取 PE 文件名和下载地址。Rust 回归验证同一份清单中的客户端 Markdown 日志仍正常读取。 [版本清单解析及回归](../rust/src/online.rs) |
| API 响应编码 | 公告、更新和 HPM 分类请求支持未压缩 JSON、gzip、大小写混合的 GZip 和旧式 x-gzip，并沿用旧版 Fetch 忽略 UTF-8 BOM 的行为。三个接口各以旧版 Fetch 和实际 Rust 客户端回放两种 gzip 别名，修复前六个场景失败，修复后均通过。标准 gzip、旧 BOM 响应和损坏压缩体也有回归覆盖。客户端更新的二进制传输继续请求未压缩响应，遇到带压缩标记的响应会保留部分文件和续传记录。 [旧版 API](../src/view/controller/online/online.ts) · [在线客户端与测试](../rust/src/online.rs) · [二进制续传测试](../rust/src/online/download.rs) |
| 当前默认 API 与 TLS | 当前公告使用 `data.data.client`，旧版与先前 Rust 均只读 `data.client`。新版接受两种结构。首先用系统 `curl` 取得只读 HTTPS 响应并回放原始 JSON。修复 Linux 未读取系统证书库导致的 `UnknownIssuer` 后，Rust 直接对默认服务完成三项 HTTPS GET，读到公告、两类版本信息、24 个分类及 556 条模块记录。回环 HTTPS 夹具验证了未受信 CA 的拒绝、临时测试进程信任专用测试 CA 后的成功和主机名不匹配时的拒绝。Linux 发布版 `235df778…` 正常启动，通过标题栏搜索显示了实际在线目录中的 DiskGenius，并正常关窗。 [Rust TLS 配置](../rust/Cargo.toml) · [公告结构及测试](../rust/src/online.rs) |
| 系统 PE 设置 | 启动等待时间输入框按旧版尺寸和两种主题配色呈现。Linux 对照补充深色、浅色截图。原生鼠标和键盘测试验证点击聚焦、增加、下限、输入和上限，以及切回系统 PE 后恢复原设置。实际写入 BCD 等待时间待 Windows 验证。 [旧版设置](../src/view/page/setting.tsx#L78) · [原生控件](../rust/ui/page-controls.slint) |
| 启动等待时间的步进 | Shift＋↑／↓ 或 Shift＋点击上下按钮，以 10 秒为一步。超出 3–600 秒边界的整步不会改变数值。鼠标长按重复沿用按下时的 Shift 状态。Linux X11 在 100% 与 125% 对照旧 React 和 Slint 的普通点击、组合键、长按及边界。 [数字输入框](../rust/ui/page-controls.slint) · [原生回归测试](../rust/src/controller/integration_tests.rs) |
| 启动等待时间的卷归属 | 启动等待编辑和保存使用当前 Windows 系统卷上的 HotPE 安装。Linux 使用同一物理盘上的两个已安装卷重现误显示，验证选择数据卷时仅保存该卷壁纸，保留系统卷壁纸和等待时间。选择系统卷时仍显示输入，并检查 3–600 秒范围。实际 BCD 写入待 Windows 验证。 [设置控制器](../rust/src/controller.rs) · [回归测试](../rust/src/controller/integration_tests.rs) |
| 设置的当前安装 | 选择链接和盘符位置与旧版两种主题对照，行中文字的起点相差约 1–2 px。纯盘符显示为 `C:` 形式，较长的挂载路径仍可显示。Linux 鼠标事件测试验证多安装时可点击选择，单安装时隐藏入口。 [旧版设置](../src/view/page/setting.tsx) · [原生设置](../rust/ui/pages.slint) |
| PE 目标选择 | 浅深主题、100% 和 125% 的 Linux 对照中，选择框和确定按钮的像素边界与旧版一致。选择普通卷显示 `E:`，完整挂载路径保持原样。控制器用磁盘身份和卷根路径校验选择，Linux 夹具复现选项已拔除、原磁盘 ID 由其他卷复用和清单读取失败。拒绝过期选项，同时保留仍有效的安装，Esc 可以退出弹窗。 [弹窗](../rust/ui/pages.slint) · [界面控制器与测试](../rust/src/controller.rs) |
| Windows 磁盘信息的辅助 CIM 查询 | 当 Windows Storage 仍提供磁盘、分区和卷信息时，辅助 `Win32_DiskDrive` 查询失败不再清空清单。PowerShell 离线夹具覆盖成功、失败、部分失败及 Storage 不可用。Rust 清单测试验证辅助身份来源缺失时仍可发现已有 HotPE，且拒绝对身份未验证的 U 盘写入。真实 Windows 上的枚举和热插拔待实测。 [清单脚本与测试](../rust/src/platform/windows/inventory.rs) |
| 下载地址兼容 | 按原顺序尝试有效地址，跳过格式错误的候选。无 SHA-256 时备用镜像独立暂存，失败后保留主镜像的续传进度。Linux 测试覆盖同大小的不同内容和全部地址无效。无权威摘要时，同一地址在两次请求之间变更内容仍无法完整校验。 [下载实现](../rust/src/online/download.rs) |
| 更新清单缺少主地址 | 主下载地址显式为 `null` 时继续解析客户端和 PE 的独立记录，已发布的备用地址仍可用于下载。固定旧 API 格式夹具复现整个清单被拒绝并验证修复，未请求生产更新源。 [响应解析测试](../rust/src/online.rs) |
| 无 SHA-256 的客户端续传 | HTTPS 客户端包的断点续传要求下载源、重定向后地址和强 ETag 匹配。服务器返回不同文件或无法提供强验证值时重新完整下载。Linux 回环测试复现同大小包替换后旧字节被错误发布，并覆盖匹配、变更和弱 ETag。Windows 的线上更新待实测。 [续传实现与测试](../rust/src/online/download.rs) |
| 同版本客户端缓存损坏后的重试 | 已下载的托管客户端更新包大小或 SHA-256 不符时，先把原字节保存在独立目录，再尝试相同发布版本。普通镜像与模块继续使用原缓存行为。Linux 复现旧代码在访问下载源前持续失败，修复后覆盖后续网络失败、取消和再次重试，以及有效缓存恢复和外部路径保护。 [下载及回归](../rust/src/online/download.rs) |
| 下载 PE 后检查更新 | 校验镜像并写入缓存后重新请求更新信息，刷新本地资源并恢复首页交互。更新请求失败时保留已验证的镜像，记录在线错误。回环服务延迟响应，验证请求到达时镜像已入库，窗口等待响应后释放交互锁并应用新版元数据。 [旧版流程](../src/view/controller/dlRes.ts) · [原生回归测试](../rust/src/controller/integration_tests.rs) |
| 单个 ISO 无法读取 | 目录扫描遇到一个无法打开、临时被锁定或提前结束的候选文件时，继续寻找其他完整镜像。Linux 用真实文件权限复现旧镜像因新版不可读而消失，修复后可用旧镜像逐字节导出。直接指定不可读镜像仍会报告错误并保留已有输出。Windows 独占文件锁夹具已编译，待实测。 [缓存扫描](../rust/src/local/media.rs) · [数据测试](../rust/src/local/tests.rs) |
| 可选镜像为空的更新清单 | API 响应中 `download_url_github` 缺失或为 `null` 时，仍可读取主下载地址及同一清单中的另一项更新。Linux JSON 夹具先复现旧 Rust 解析失败，再核对修复后的 PE 和客户端记录。下载阶段沿用 URL 校验。 [更新清单与测试](../rust/src/online.rs) |
| 模块目录的空下载地址 | 单条模块的 `link` 为 `null` 或缺失时仍可显示目录和同分类其它模块。无地址的下载继续由现有 URL 校验报告错误。离线 API 夹具复现了单条空地址造成整个目录解析失败，验证正常条目保留原下载地址。 [目录解析与测试](../rust/src/online.rs) |
| 还原 U 盘 | 允许对仍有可识别 HotPE 安装且缺少 EFI 的选中 U 盘执行还原预检。保留目标身份、系统盘保护和还原后布局校验。Linux 使用单分区磁盘夹具验证，与免格更新的布局要求分别验证。实际写盘待 Windows 验收。 [还原实现](../rust/src/platform/windows/usb.rs) |
| 安装、更新、卸载进度 | 恢复旧版的蓝色当前步骤卡片、绿色完成标记和灰色等待编号。Linux 在深浅主题、100% 和 125% 下对照系统安装与卸载、U 盘制作、免格更新和还原共 20 组，当前卡片边缘相差最多 1 个物理像素，加载图标范围相差最多 2 个物理像素。系统空闲、已选 U 盘和 ISO 复制画面在修复前后逐像素一致。 [安装控件](../rust/ui/pages.slint) · [视觉夹具](../rust/visual/fixtures.json) |
| 安装前提示和结果 | 安装或导出缺少镜像、设置或下载模块缺少 PE 安装时，恢复旧版 5 秒提示。确认期间失去镜像时仍停止执行。恢复安装、更新和还原的标题、操作说明及 5／10 秒时长，U 盘失败追加底层诊断。Linux 控制器用模拟事件验证。实际启动 Linux 软件渲染发布版，点击「开始生成」显示缺少镜像的提示，关闭后退出码为 0，便携夹具目录仍为空。实际写盘结果待 Windows。 [分派和事件](../rust/src/controller.rs) |
| U 盘确认和旧安装识别 | Linux 的原生界面测试验证 Escape 取消和确认期间盘号被其他设备复用时拒绝执行。旧盘识别只接受可解析的发布版本、普通配置文件和真实模块目录，仍支持缺少安装方式的历史标记。安装与缓存使用相同的 ISO 版本判定，支持早期日期版本。 [界面集成测试](../rust/src/controller/integration_tests.rs) · [旧数据识别](../rust/src/local/media.rs) |
| U 盘警告和设备标注 | 警告默认聚焦取消，键盘焦点在弹窗内循环，点击遮罩取消后恢复触发按钮焦点。下拉列表和警告共用磁盘编号、名称、容量及全部可见盘符。警告保留目标设备信息，字数和焦点边框与旧版略有差异。Linux 清单测试验证数字文件系统类型 `6` 和 `14` 分别识别为 FAT32 和 NTFS。 [界面测试](../rust/src/controller/integration_tests.rs) · [清单测试](../rust/src/platform/windows/inventory.rs) |
| 系统启动等待时间 | 系统安装和设置共同回读 BCD 等待时间。Linux 模拟命令返回成功但读回旧值，验证报告失败并回退原值，原来没有超时字段时移除新增字段。实际 Windows 配置写入和引导仍待验证。 [系统操作测试](../rust/src/platform/windows/system.rs) |
| 系统 PE 引导镜像回读 | 安装与换版写入 BCD 后，`osdevice` 必须与已验证的 `device` 指向同一 HotPE WIM。Linux 夹具验证正确值及大小写变体通过，缺字段、旧盘符或旧镜像路径导致失败并执行回退命令。真实 Windows 的 BCDEdit 读回及引导待实测。 [安装读回和回退测试](../rust/src/platform/windows/system.rs) |
| 系统 PE 引导分区回读 | 新建或更新后，WIM 的 `device`、`osdevice` 和内存盘的 `ramdisksdidevice` 分别核对系统卷。接受系统盘符及 `QueryDosDeviceW` 证实属于该盘符的原生卷别名。夹具覆盖两个 WIM 字段同时指向错误盘符、SDI 字段缺失、SDI 指向错误卷及正确的混用别名。实际 BCDEdit 和分区别名待 Windows 实测。 [系统卷校验](../rust/src/platform/windows/system.rs) |
| 更新或移除已有系统 BCD 条目前的归属 | 安装、换版、卸载和等待时间设置在写入前核对当前系统卷。已存在的 WIM `device`、可见的 `osdevice` 及 SDI 分区必须对应该卷或其已验证的原生别名。测试覆盖同卷别名、其他盘符、其他原生卷、`[boot]`、`[locate]` 和缺少 SDI 卷。缺少 `osdevice` 的历史条目仍可在已确认 `device` 归属时修复。 [归属和事务测试](../rust/src/platform/windows/system.rs) |
| HPM 取消和旧续传状态 | 取消时清理任务自己的不完整缓存和续传标记，工作线程提前返回也会检查。清理失败会保留任务并显示错误。旧盘只剩 `.aria2` 时可重新下载，在模块成功发布后清理旧标记。Linux 原生集成覆盖同名模块在两盘同时传输、只取消一盘、目标另一盘的重试、原样发布和管理页刷新。 [取消分派](../rust/src/controller.rs) · [缓存测试](../rust/src/online/hpm_resume.rs) · [界面集成测试](../rust/src/controller/integration_tests.rs) |
| HPM 关闭后续传 | 旧版正常退出未调用主动取消的文件删除路径。Rust 回归夹具复现了修复前关闭窗口会删除 `.part` 和 `.aria2`，修复后新控制器保留并复用两者，主动取消仍清理自己的缓存。用真实 Linux aria2 1.37.0 和回环服务，在一次分段记录保存后结束传输，后续请求从第 9,355,264 字节续传，最终内容逐字节一致。续传从最近保存的分段记录继续。 [关闭与取消分派](../rust/src/controller.rs) · [下载实现](../rust/src/online/download.rs) · [界面回归测试](../rust/src/controller/integration_tests.rs) |
| HPM 损坏或过时的续传数据 | 旧进度文件为空，或旧数据大于目录中当前同名模块时，跳过这些字节并重新下载。只有新文件验证通过且旧文件在下载期间未变更才替换，失败或取消会保留旧数据。两种情况均在 Linux 临时卷覆盖。 [续传和发布测试](../rust/src/online/hpm_resume.rs) |
| HPM 任务顺序 | 任务列表按加入顺序显示，失败任务重试后移到末尾，进度刷新沿用当前顺序。Linux 使用两个独立临时卷和受控输出，验证按顺序显示、逐项取消和重试仍绑定原目标。 [任务模型](../rust/src/controller/view.rs) · [界面集成测试](../rust/src/controller/integration_tests.rs) |
| 同一物理盘上的 PE 安装 | 模块任务和缓存按安装卷及模块文件名区分。同盘两个安装的枚举顺序变化时，进度、取消、重试仍跟随原卷。Windows 清单提供一致的卷 GUID 时，从安装标记读取到模块落盘均使用该卷路径，界面继续显示盘符。启用或禁用模块时，重命名继续使用 GUID 路径。缺少 GUID 时沿用磁盘及盘符复核。早期 Rust 候选曾用可复用的枚举别名暂存，旧缓存原样保留。Electron 版盘内续传文件仍按目标卷读取。Linux 受控下载及清单夹具覆盖枚举顺序、同名任务和旧盘符被复用，GUID 写入待 Windows 实机。 [清单](../rust/src/platform/windows/inventory.rs) · [控制器](../rust/src/controller.rs) · [模块重命名](../rust/src/local/hpm.rs) |
| HPM 任务进度文案 | 任务列表使用旧版「请求中」及包含百分比、速度、剩余时间、已下和总容量的文案。Linux 受控进程夹具验证两条并发记录的相同格式。首页继续显示首页进度格式。 [任务模型](../rust/src/controller/view.rs) · [界面集成测试](../rust/src/controller/integration_tests.rs) |
| HPM 旧目录与启用状态 | 迁移时现有目录中同名、同内容的模块保留其启用或禁用状态，校验后才移除旧副本。内容冲突时保留原文件并报告冲突。Linux 回归夹具覆盖旧 `.HPM` 与当前 `.HPM.off` 并存，以及新目录没有此模块时迁移旧目录中的两种状态。 [模块迁移](../rust/src/local/hpm.rs) · [数据回归测试](../rust/src/local/tests.rs) |
| 系统中更新保留自定义模块元数据 | 更新重新部署模块目录后，保留自定义 HotProgMods 和 HotPEModule 的内容、启用状态、修改时间及 Windows DOS 文件属性。Linux 回归夹具覆盖默认模块覆盖和自定义模块保留。隔离 Wine 10.0 中的 Windows GNU 测试复现旧实现重置自定义模块修改时间，修复后逐文件核对内容、状态、时间和 DOS 属性。 [更新部署](../rust/src/platform/windows/system.rs) · [文件元数据](../rust/src/platform/windows/metadata.rs) |
| HPM 迁移修改时间 | 隔离 Wine 验证旧 `xcopy` 的复制阶段保留源修改时间。新版将该时间写入暂存文件后再发布，已有同内容的目标副本保留自己的修改时间。Linux 红绿回归与 Wine x64 专项测试通过。 [模块迁移](../rust/src/local/hpm.rs) · [回归测试](../rust/src/local/tests.rs) |
| HPM 管理中的旧副本 | `HotProgMods` 的完整当前模块优先显示。同一逻辑名在当前模块启用或禁用时均遮蔽旧目录的副本，保留两个文件。未完成的当前模块仍允许显示完整旧模块，不同名称的旧模块照常显示。Linux 夹具复现禁用后多出一条启用记录，并验证启用、禁用和大小写不同的同名文件。 [模块枚举](../rust/src/local/hpm.rs) · [数据回归测试](../rust/src/local/tests.rs) |
| HPM 操作的目录归属 | 模块管理发起启用、禁用和删除时记录选中的目录，后台在锁内重新核对。选中的模块已移除时操作失败，另一目录里的同名文件保持原样。Linux 回归覆盖从当前目录退到旧目录以及相反方向的竞态，并验证用户可以在刷新后明确选择另一份模块进行操作。隔离 Wine 同一夹具中，前一候选 `e7ac5f8f…` 会误删旧目录里的同名测试文件，新候选 `bed9f74d…` 报告原目录找不到模块，并保留两个测试文件的原字节。 [界面分派](../rust/src/controller.rs) · [数据回归测试](../rust/src/local/tests.rs) |
| HPM 手动文件名与描述 | 手动命名的模块按旧版显示完整文件名，包括原扩展名和大小写。标准四段命名保留作者、版本和描述规则，预装标记沿用旧版描述的截取范围。实际旧版读取函数与 Rust 临时文件夹具核对 5 个名称和标记样本。 [名称解析](../rust/src/local/hpm.rs) · [回归测试](../rust/src/local/tests.rs) |
| HPM 孤立续传标记 | 迁移、启用和普通发布时核对目标的 `.aria2` 与 `.part`。有同名残留时保留原完整模块和续传文件，避免完整模块落入未完成状态。Linux 夹具复现迁移后模块消失，覆盖启用、普通发布和清除残留后的重试。 [模块操作](../rust/src/local/hpm.rs) · [数据回归测试](../rust/src/local/tests.rs) |
| ISO 缓存与暂存文件 | 独立验证通过的 ISO 在同名 `.part` 或 `.part.aria2` 存在时仍可显示和导出，暂存数据按原字节保留。直接附在 ISO 名称后的 `.aria2` 仍依照旧下载格式标记未完成镜像。Linux 夹具验证扫描、导出及字节一致性。 [ISO 与缓存测试](../rust/src/local/tests.rs) |
| 无摘要 PE 镜像的续传来源 | 原生客户端在启动 aria2 之前为同名 ISO 暂存对记录下载地址的 SHA-256。换源时只重建绑定的暂存对，已完成镜像与其他任务文件保留。旧版无来源记录的暂存对仍可首次续传，固定地址内容替换仍依赖发布摘要来校验。真实 aria2 的回环测试复现旧实现将两个同大小文件拼接，修复后换源从头请求，新文件的 SHA-256 与源文件一致。 [续传实现与测试](../rust/src/online/download.rs) |
| Rock Ridge ISO 解包 | 随包 Windows 7-Zip 的详细清单会给普通 Rock Ridge 条目输出空 `Symbolic Link = ` 字段。原生校验现在接受这种普通条目，继续拒绝有目标的符号链接、硬链接和不安全路径。隔离 Wine 中，候选 `bed9f74d…` 在写入前拒绝了有效镜像，候选 `e4292728…` 安装成功。随包 7-Zip 实际解包两份测试 ISO，各路径大小写与文件哈希均通过核对。 [清单校验及回归](../rust/src/platform/windows.rs) |
| 官方 PE 镜像归档预检 | 对 1,109,088,256 字节的 `HotPE-V2.8.251018.iso` 请求 37 个精确字节范围，读取约 2.17 MB 的 UDF 元数据。主下载地址与 GitHub 镜像的描述符相同。在隔离 Wine 中用旧版与 Rust 随包的相同 Windows 7-Zip 25.01 检查稀疏夹具，默认和强制 UDF 都列出 50 个条目，六个必需引导和安装文件齐全，路径与链接检查通过。另下载了完整 ISO 并校验与官方发布的 SHA-256 一致。 [官方发布](https://github.com/VirtualHotBar/HotPEToolBox/releases/tag/251018) · [归档预检](../rust/src/platform/windows.rs) |
| 模块管理长标题 | 恢复旧版的标题换行、末行「预装」标签和卡片增高。900×640 下新旧首张长标题卡均为 86 px，下一张卡均从 y=256 开始。Linux 原生窗口验证 900→800 px 缩放、折叠分组、点击操作和滚动到底部后点击末项。标签底色和字体抗锯齿仍存在差异。 [模块卡片](../rust/ui/pages.slint) · [截图夹具](../rust/visual/fixtures.json) |
| 页面按钮的空格键 | 旧版在释放空格时触发按钮。原生页面按钮恢复这一时机，按住或重复按下空格时保持等待，移走焦点会取消待触发动作。Linux X11 和 Slint 事件测试用模块管理的「删除」验证释放时只触发一次，移焦再返回后释放仍不会触发，Enter 和鼠标继续可以操作。 [按钮组件](../rust/ui/page-controls.slint) · [原生指针和键盘测试](../rust/src/controller/integration_tests.rs) |
| U 盘自保护 | 写盘前将客户端程序、便携目录及临时目录与目标卷的盘符、挂载目录和卷 GUID 核对。无法解析客户端路径所属挂载点时拒绝继续。Linux 测试覆盖扩展路径、大小写、同名前缀目录和清单返回的独立 GUID。真实 Windows 挂载点解析仍待验证。 [清单与自保护测试](../rust/src/platform/windows/inventory.rs) |
| Windows 卷 GUID 查询的盘符根 | 对形如 `\\?\C:\` 的精确盘符根，查询 GUID 时传入 `C:\`，保留原始路径做设备比对。目录挂载、UNC 和 GUID 路径继续按原路径查询。隔离 Wine 10.0 的 WIN32 探针复现扩展盘符根返回 4390、普通盘符根返回 GUID，旧候选在启动任何磁盘工具前拒绝操作。Rust 夹具覆盖窄范围转换。 [卷保护实现和测试](../rust/src/platform/windows/inventory.rs) |
| U 盘重新枚举 | 等待分区稳定时，短暂清单错误与未完成布局共用最多 8 次只读重试。启用 PartAssist 前再次读取并核验磁盘。如果 DiskPart 已成功且最新清单证实分区正确，直接继续。如果身份仍无法确认，停止写入。清单出现两个不同设备共用同一磁盘编号时也拒绝写入。Linux 夹具覆盖迟到的清单、持续身份错误、需要回退及 DiskPart 明确失败。真实 Windows 的分区转换和设备重新枚举待实测。 [U 盘重试测试](../rust/src/platform/windows/usb.rs) · [磁盘清单测试](../rust/src/platform/windows/inventory.rs) |
| U 盘免格更新的数据回退 | 备份记录数据卷 GUID。原挂载名和数据卷身份核对通过后才写入。更新失败且 EFI 路径已失效时，仍可独立按原数据卷 GUID 恢复。GUID 改变或冲突时保留备份，清单没有 GUID 时继续要求原有配对卷信息以验证目标。自动回退同时恢复托管项目的修改时间和 Windows DOS 属性。自动回退失败时保留备份文件内容。Linux 夹具覆盖 EFI 不可访问、盘符复用、旧清单、修改时间和链接拒绝。 [更新及回退测试](../rust/src/platform/windows/usb.rs) |
| 无盘符 EFI 的免格更新 | GPT 和非活动 MBR 可在验证临时布局后按卷 GUID 更新，格式化成功后才接受重新分配的 EFI 卷 GUID。封存的活动 MBR `0xEF` 增加按两个卷 GUID 原地更新的路径。先独立核对两个卷的物理范围和已识别的 FAT32 BOOTMGR 引导扇区，再备份和替换文件，写后复核原挂载状态、分区类型和引导区。原有需要临时挂载的路径仍先验证编号与物理角色一致。Rust 夹具覆盖冷、热枚举、格式化后 GUID 更新、范围变化、卷身份冲突和引导扇区漂移。 [免格更新与回退](../rust/src/platform/windows/usb.rs) · [引导区核验](../rust/src/platform/windows/usb_boot.rs) |
| 旧版 U 盘还原工具 | DiskPart 命令失败时，重新验证原目标后，采用 FBinst RAW、PartAssist 重新建立单个 NTFS 主分区，再用 PECMD 转成 exFAT。确认无分区且为 RAW 时才执行初始化，读回空 MBR 后继续。格式化前从 Windows 读取挂载盘符的卷 GUID 并核对刚创建的卷。成功后仍要求读回单个普通 exFAT 主分区。已经执行完 DiskPart 但最终读回失败时，报告读回错误。 [旧还原流程](../src/view/controller/Install/toUDisk.ts#L207) · [回退及校验](../rust/src/platform/windows/usb.rs) |
| 旧版工具制作回退的盘符校验 | PartAssist 创建分区后，先识别所选 MBR U 盘上互不重叠的 NTFS 数据分区和活动 FAT32 EFI 分区。调用 PECMD 转换 exFAT 前，再核对数据分区的范围、卷 GUID 和实际盘符挂载。Linux 回归覆盖盘符被重新分配、数据卷缺少或更换 GUID、两卷 GUID 重复和分区范围变化。新候选的首次制作回退已有真实 WinPE 的分区、格式化和读回证据。 [回退及校验](../rust/src/platform/windows/usb.rs) |
| 使用 PartAssist 写入 EFI 文件 | 制作 U 盘时，原生写入遇到权限错误可尝试 PartAssist。写前和写后均核对同一设备、活动 FAT32 分区的非零起始偏移及容量、挂载盘符和卷 GUID。写前验证该卷可读，写后逐个比对暂存引导文件字节。Linux 夹具覆盖数据文件隔离、错误目标、分区起始偏移单独变化、缺失或损坏文件。真实 Windows 上需验收随包版本对临时可见的 FAT32 分区的支持。 [旧写入流程](../src/view/controller/Install/toUDisk.ts#L135) · [原生回退](../rust/src/platform/windows/usb.rs) |
| 旧版 U 盘路径的剩余验收 | 原版首次制作另有 OmniFs 数字目标回退，实际写入前须独立证明该编号与所选磁盘及分区的对应关系。旧版免格更新依赖 PartAssist 格式化并重写隐藏的 EFI。Rust 可在双卷与引导区能够独立核验时原地更新封存的 EFI 文件。仍需覆盖旧版引导区不满足该校验、需临时挂载的真实设备。原生 DiskPart 制作、引导扇区以及同一成品盘的 Legacy 与 UEFI 启动见运行记录。 [旧 USB 流程](../src/view/controller/Install/toUDisk.ts) · [OmniFs 手册](https://guardiannetworksolutions.com/wp-content/uploads/2014/01/Ghost_imp_guide.pdf#page=497) |
| OmniFs 在 UEFI WinPE 的只读探测 | 随包 `OmniFs.exe info` 在官方 HotPE 客体实际运行。512 MiB 工作盘的 `C:` 卷由 OmniFs 显示为 `1:1`，512 MiB 磁盘对应 DiskPart 磁盘 0。3 GiB USB 由 OmniFs 显示为磁盘 2，设备序列号 `HPQAREMOVABLE01` 与虚拟测试配置匹配，对应同一客体中的 DiskPart 磁盘 1。另从 `1:1` 将测试启动脚本只读复制到 RAM 卷，用 Windows `fc /b` 核对无差异。这组映射仅在该夹具观察到。OmniFs 写盘回退仍需独立确认设备和分区身份及实际写后读回。 [旧版调用](../src/view/controller/Install/toUDisk.ts#L153) |
| OmniFs 的双分区只读读回 | 从客户端制作的 3 GiB 成品盘启动官方 WinPE，进入桌面后只读接入另一张同容量测试盘和工具盘。随包 i386 OmniFs 通过序列号正确区分成品盘与测试盘，列出测试盘的 `3:2` 为 FAT32 EFI 卷 `G:`，`3:1` 为数据卷 `F:`。测试盘的实际 MBR 槽为 EFI 第 2 项和数据第 4 项。两条 `copy` 命令均返回 0，复制到 RAM 的 `Boot\BCD` 及 `HotPE\confi.ini` 分别与 Windows 通过原卷盘符读取的字节一致。OmniFs 将数据卷显示为 NTFS/HPFS，Windows `fsutil` 及离线磁盘读回确认它是 exFAT。上述证据覆盖当前布局的读取，写入仍待独立验收。 [旧版调用](../src/view/controller/Install/toUDisk.ts#L153) |
| OmniFs 的 FAT32 单文件写入 | 在官方 AMD64 WinPE 接入 1,536 MiB 封存 EFI 的可写副本及同容量只读对照盘。通过设备序列号、EFI 物理范围、卷 GUID 和盘符核对 Windows 指向，再从 OmniFs 的数字目标读回同一份 100 字节标记。唯一一次 OmniFs 写入在该 EFI 卷创建了第二份 100 字节文件，工具退出 0，Windows 通过卷 GUID 独立读回其完整字节。关机离线复核两个新增文件、原有 6 个启动文件、MBR、FAT32 主备引导扇区、第 12 相对扇区及 534,742,016 字节的 exFAT 数据分区。启动盘、输入盘和只读对照盘均零写入。此项通过已挂载 FAT32 的单文件写入。 [旧版调用](../src/view/controller/Install/toUDisk.ts#L153) |
| OmniFs 的预封存 FAT32 目录写入 | 在同版官方 WinPE，用独立的 `0x0C` 活动 FAT32 克隆验证目录参数。原生探针把设备序列号、物理范围与卷 GUID 对上 Windows `I:`，从 OmniFs 的 `4:2` 读回唯一标记。只读对照盘在本次运行对应 `2:2` 和 `F:`。随包 OmniFs 退出 0，Windows 逐字节读回新增的四个文件，包括两层子目录和长文件名。关机离线确认只增加预期目录树，无来源包装目录，原 EFI 文件、MBR、FAT32 主备启动扇区和 EFI 之外的区域逐字节保留。启动、传输和对照盘均零写入。 [旧版调用](../src/view/controller/Install/toUDisk.ts#L153) |
| WinPE 客户端 OmniFs 回退夹具排查 | x64 候选 `0541f829…` 从正常界面对一次性 1,536 MiB 虚拟盘开始制作，真实 DiskPart 完成 exFAT 和活动 FAT32 分区。夹具把同一 FAT32 卷的 `H:` 与 `U:` 计为两个卷，在创建用于触发权限错误的文件之前停止。只读探针和 `mountvol` 核对二者的同一 GUID 及物理范围，EFI 保持预封存状态且无启动载荷。客户端显示失败，测试工具拒绝了后续的分区回退调用，启动、传输和只读对照盘均零写入。WinPE RAM 中的原版 DiskPart 已逐字节核对恢复。此轮未进入客户端 OmniFs 写入。 [U 盘流程](../rust/src/platform/windows/usb.rs) |
| WinPE FAT32 只读文件替换 | 修正后的夹具通过卷检查，并在同版官方 WinPE 上运行与 Rust 暂存文件提交相同的 `MoveFileExW` 替换调用。目标是该次测试新建的 29 字节只读文件，Win32 返回 `ERROR_ALREADY_EXISTS`（183），文件保持只读且内容原样。Rust 仅在暂存文件最终替换返回 183 且能复核目标是非重解析点的只读普通文件时将它识别为可回退写入。常规同名冲突保留原错误。EFI 回归覆盖这两种错误分派，Windows 条件测试覆盖目标类型和属性筛选。 [文件提交](../rust/src/platform/windows.rs) · [EFI 回退测试](../rust/src/platform/windows/usb.rs) |
| Rust 制作流程的 OmniFs 回退 | 仅在首次制作的已挂载活动 MBR FAT32 EFI 卷启用。原生复制报告符合回退条件的错误且 PartAssist 写入失败后，核对数据、EFI 卷 GUID 和物理范围、原生 USB 序列号与 OmniFs 清单，并用独占随机标记验证数字目标。将指定版本 OmniFs 绑定到 Windows 作业后运行。对整个 EFI 启动载荷逐文件读回，清理标记后才继续制作。厂商数字编号只在每次重新核对时有效，设备枚举变化或结果不可核实时终止。未挂载 EFI 和客户端 exFAT 回退待验收。 [OmniFs 实现](../rust/src/platform/windows/usb/omnifs.rs) · [清单解析与测试](../rust/src/platform/windows/usb/omnifs_info.rs) |
| WinPE 客户端 EFI 三段回退通过 | 候选 `b8a95b10…` 从正常界面在独立 1,536 MiB 测试盘完成首次制作。真实 DiskPart 分区后，夹具在选定 FAT32 卷造出只读替换失败，探针返回 Win32 183。新版进入 `/whide:1` 路径，受控 PartAssist 替身拒绝写入，正常客户端调用随包 OmniFs，其后真实 DiskPart 封存 EFI。界面显示安装成功，数据卷读回 `260101` 和 `UDisk`。关机后离线确认六个 EFI 文件与夹具逐字节一致，原只读样本已被替换，回退标记已清理。EFI 为活动 `0xEF`，FAT32 主备引导扇区和续段通过校验。数据卷保持 exFAT，启动盘、传输盘和对照盘均零写入。该 ISO 夹具用于文件与引导结构核对。 [EFI 写入流程](../rust/src/platform/windows/usb.rs) |
| WinPE PartAssist `/whide:0` 写 exFAT 未通过 | 在官方 AMD64 WinPE 以随包 i386 PartAssist 在独立的 1,536 MiB 盘上执行旧版参数。两个卷分别是非活动 MBR 第 1 项 `0x07` exFAT 和活动第 2 项 `0x0C` FAT32。写前独立核对序列号、盘号、范围、GUID 和盘符，确认目标有 533,397,504 字节可用。工具退出 0，日志显示「复制文件出错，可能是目标路径不正确或空间不足」。Windows 读回找不到任何一个预期文件。关机后独立解析 exFAT 目录，原文件及 DOS 属性一致。全盘 SHA-256 与开始前相同，两个卷和 MBR 的所有字节一致。启动、传输和同容量只读对照盘的写入计数均为零。 |
| WinPE OmniFs 在 exFAT 新建单文件通过 | 在另一台同版 WinPE 中，从磁盘序列号、Windows 盘号、两个数据卷的 GUID 和物理范围确认可写 `F:` 与同容量只读 `H:`。OmniFs 将两卷列为 `NTFS/HPFS`，分别对应 `3:1` 和 `4:1`。先从 `3:1` 逐字节读回原配置及独有的 82 字节标记，再用随包 i386 OmniFs 向该卷根目录写入一个原先不存在的 315 字节文件。工具退出 0，Windows 和关机后的 exFAT 独立解析均通过字节比较。原有文件及 DOS 属性、EFI 区和盘上数据卷之外的字节一致。启动、输入和对照盘在关机时仍零写入。此项仅覆盖已挂载 exFAT 根目录的新建单文件。 |
| WinPE OmniFs 在 exFAT 合并目录未通过 | 在独立介质上独立核对数据卷 GUID、盘符、范围、两块盘的序列号和独有标记。随包工具复制目录时退出 0，普通同名文件从 40 字节正确替换为 53 字节，原有同级文件保持原样，并成功创建了空目录。Windows 找不到四个原始长路径。关机后离线确认三份内容以缩短名写入，其中包括中文名。两份同前缀二进制文件在同一短名下只剩第二份，第一份内容缺失。原数据文件及 DOS 属性、完整 EFI 区和数据卷之外的字节均一致，三个只读盘零写入。本轮记录为目录合并失败。 |
| 首次制作数据卷的厂商工具回退 | Rust 使用原生文件复制。PartAssist 在已测的可见 exFAT 布局报错。OmniFs 已通过单文件创建，目录合并未通过完整路径核对。只读目标文件的替换及客户端数据卷回退仍待验收。客户端验收还需核对 `UDisk`、发行版本、模块目录和隐藏及系统属性。 [旧版数据卷路径](../src/view/controller/Install/toUDisk.ts#L156) · [原生数据卷写入](../rust/src/platform/windows/usb.rs) |
| 数据载荷排除 `Boot.wim` | 旧版通过 `-xr!Boot.wim` 按文件名递归排除。Rust 首次制作和免格更新的共用复制逻辑现在排除 `HotPE` 目录任意层级的同名条目，匹配时忽略大小写。回归检查顶层和嵌套成员未进入数据卷，仍复制 `boot.wim.txt` 并创建模块目录。完成 EFI 写入后再次核对数据卷和 EFI 路径，然后开始数据写入。 [旧版载荷列表](../src/view/controller/Install/toUDisk.ts#L22) · [原生复制与测试](../rust/src/platform/windows/usb.rs) |
| PartAssist 的双架构只读枚举 | 在同一官方 WinPE 26100 客体，随客户端发布的 i386 `PartAssist.exe` 通过 WoW64 运行，官方 HotPE 251018 HPM 中的 AMD64 `PartAssist.exe` 也在 RAM 卷解包后运行。两次显式调用 `/list /out:` 均退出 0，并实际列出四块只读虚拟磁盘。官方 AMD64 版本在此用作独立验证，目前发布包仍使用随客户端的 i386 版本。旧工具实际写入及标准 AMD64 WinPE 的可用性继续单独验收。 [官方镜像](https://github.com/VirtualHotBar/HotPEToolBox/releases/tag/251018) |
| PartAssist 识别空白可移动盘 | 官方 WinPE 26100 测试盘原始扇区全零。Windows 将该 1,536 MiB USB 暴露成从偏移 0 开始、占满磁盘的 RAW 卷，Rust 原生清单将该记录归一为空 RAW 布局。i386 PartAssist 的 `/init:3` 返回 0，结果日志却要求先删除所有分区，QEMU 记录该步零写入。随后同一工具在同一盘执行 `/hd:3 /del:all`，日志记录成功，DiskPart 列表和直接扇区读回均确认空 MBR。上一候选在归一为空 RAW 时跳过删除。现已让制作和还原共用空盘准备流程。删除后优先等待原设备的空 MBR，持续读不到空 MBR 时重新确认是否仍为空 RAW，只有该情形才执行初始化。MBR 重建后再次独立读取布局，继续创建分区前要求空 MBR。Linux 回归覆盖命令顺序、磁盘重新枚举、旧分区残留、初始化和重建后的错误布局及设备消失。真实客户端回退单独记录。 [清单归一](../rust/src/platform/windows/inventory/native_disks.rs) · [制作回退](../rust/src/platform/windows/usb.rs) |
| PartAssist 和 PECMD 的 NTFS 转 exFAT 子流程 | 在同一空 MBR 测试盘以随包 i386 PartAssist 创建 NTFS 主分区并分配 `P:`，结果日志和退出码确认成功。原生 PnP 与卷查询使用设备序列号、盘号、分区范围和卷 GUID，独立确认待格式化的 `P:` 只映射到该测试盘。随包 i386 PECMD 的 `DFMT P:,exFAT,` 退出 0，Windows `fsutil` 将同一卷 GUID 读回为 exFAT。关机后确认只有一个非活动 `0x07` 分区，起始 32,256 字节、长度 135,234,560 字节，exFAT 主、备引导扇区均有效。三个只读磁盘均记录零写入。该项覆盖真实工具的子流程，客户端触发回退后的完整路径继续验收。 [还原回退](../rust/src/platform/windows/usb.rs) |
| 客户端 PartAssist 制作回退在 PBR 校验时中止 | x64 候选 `a8877eae…` 在官方 WinPE 26100 正常打开并确认唯一可写的 1,536 MiB 磁盘 2。测试期间以 RAM 中的拒绝替身代替系统 DiskPart，详细的一次性触发跟踪未生成。客户端实际进入随包 PartAssist 回退并写入 EFI 和数据文件。离线读回确认 exFAT 安装标记为 `260101` 和 `UDisk`，六个 EFI 文件与小型测试 ISO 逐字节匹配。主 PBR 及第 12 相对扇区与 Windows BOOTMGR 模板匹配，备份 PBR 仍含 NTLDR 引导代码，327 个不同字节均位于可执行代码。应用报告「FAT32 主启动扇区与备份不一致」，在 EFI 仍为活动 `0x0B` 时中止。启动盘和两块只读输入盘的写入计数均为 0，WinPE 的原版 DiskPart 已恢复并通过字节比对。该次客户端回退未通过最终校验。 [PBR 读回](../rust/src/platform/windows/usb_boot.rs) |
| 旧工具创建 EFI 后的 Windows FAT32 格式化 | 在失败磁盘的独立快照覆盖层上，先核对 `H:` 的物理范围和卷 GUID，再用系统 `format.com` 快速格式化成 FAT32，标准输入关闭，退出 0。按卷 GUID 直接调用同一工具时返回「无效驱动器规格」和退出码 1。对已核对的盘符运行系统 Bootsect `/nt60` 退出 0。离线读回确认 EFI 起始位置与容量不变，活动类型从 `0x0B` 变为 `0x0C`，主、备 PBR 逐字节一致且第 12 相对扇区匹配 Windows 的 BOOTMGR 代码。整个 exFAT 数据分区的 SHA-256 保持一致。已把系统格式化加入客户端 PartAssist 制作回退，安排在写入文件之前。调用前和调用后核对 EFI 分区范围、盘符与卷 GUID，同时核对数据卷。回归覆盖允许的 FAT32 类型变化、格式化后的卷 GUID 变化及两卷不能共用 GUID。 [格式化与目标校验](../rust/src/platform/windows/usb.rs) |
| WinPE 客户端首次制作的 PartAssist 回退通过 | 重新启动官方 HotPE 251018 的 AMD64 WinPE，使用已核对 SHA-256 的 x64 候选 `7b9beeb1…`。在空白虚拟盘确认磁盘 2、序列号 `HPQALEGACYAPP01` 和 1,536 MiB。一次性夹具拒绝首个 DiskPart 写盘脚本。客户端经随包旧工具、新增的 Windows FAT32 格式化和正版 Bootsect 完成制作并显示成功。后续将 EFI 封闭脚本交给原版 DiskPart，移除 `H:` 并写入类型 `0xEF`，退出 0。客户端关窗退出 0，恢复原系统工具后正常关闭 WinPE。QCOW2 完整性检查和离线读回确认非活动 exFAT 数据分区、活动 `0xEF` FAT32 EFI、 `260101` 安装标记、六个匹配测试 ISO 哈希的 EFI 文件以及主、备 PBR 和第 12 相对扇区的已验 BOOTMGR 代码。三个只读磁盘均零写入，正式成品盘哈希保持一致。这组证据覆盖真实客户端的首次制作回退。所用小型测试 ISO 用于文件和布局验证。正式镜像的固件启动见各自的 UEFI 和 Legacy 实测。 [回退实现](../rust/src/platform/windows/usb.rs) |
| WinPE 封存 EFI 的 GUID 只读校验 | 官方 HotPE 251018 的 AMD64 WinPE 重新以只读方式接入刚制作的 1,536 MiB 虚拟盘。Windows 将 EFI 和数据分区枚举为分区 1 和 2，原始 MBR 表项依次为 2 和 4。移除 WinPE 自动分配的临时盘符后，独立探针按起始偏移和长度找到唯一 EFI 卷 GUID，通过该路径读回 78 字节的 `Boot\BCD`，SHA-256 与初始写入一致。读回 `0xEF` 活动分区的主、备 PBR 和第 12 相对扇区，匹配既有 BOOTMGR 代码。QEMU 记录目标盘零写入。本例证明无盘符的文件读回及 Windows 分区编号变化。 [Windows 卷枚举](../rust/src/platform/windows/inventory/native_volumes.rs) · [MBR 物理布局](../rust/src/platform/windows/usb.rs) |
| WinPE FAT32 文件写入的临时脏位 | 在独立可写副本，探针通过无盘符 GUID 创建、读回并删除随机标记。原 BCD 字节、分区范围和 `0xEF` 保持一致。写入后主引导扇区短暂变化。离线重算确认变化哈希精确对应 `0x41` 字节的 `0x01` 位，空闲后的主、备引导扇区和第 12 相对扇区逐字节等于原盘。客户端在初始校验后只容许这种主扇区临时脏位，备份扇区及其他位仍逐字节核验。回归覆盖严格校验、临时位、表面检查位和备份漂移。 [引导区校验与回归](../rust/src/platform/windows/usb_boot.rs) · [Windows FastFAT](https://github.com/microsoft/Windows-driver-samples/blob/main/filesys/fastfat/verfysup.c#L829-L940) |
| WinPE 封存 EFI 免格更新通过 | x64 候选 `34823e15…` 通过正常界面从 `260101` 更新至 `260102`，显示「更新成功」，关窗退出 0。WinPE 重新接入后仍将 EFI 枚举为 1、数据分区枚举为 2。更新后 `mountvol` 显示原 EFI 卷 GUID 仍无挂载点，`attrib` 读回数据卷安装标记的系统与隐藏属性。QCOW2 检查和离线读回确认 MBR、两个分区范围、FAT32 主和备引导扇区及第 12 相对扇区逐字节不变，6 个 EFI 文件与更新 ISO 匹配。测试前置入的普通文件和禁用 `.HPM.off` 模块逐字节保留，另三个磁盘零写入。本项使用独立虚拟盘与不可引导的传输夹具，覆盖按卷 GUID 原地更新。 [免格更新](../rust/src/platform/windows/usb.rs) |
| WinPE 客户端还原的 PartAssist 回退通过 | 同一官方 WinPE 以可写方式接入该初始成品的独立副本。x64 候选 `7b9beeb1…` 在正常界面确认磁盘 2 后，一次性夹具识别序列号 `HPQALEGACYAPP01`，在写入前返回 31 拒绝首个 DiskPart 还原脚本。客户端通过随包 FBplus、PartAssist 和 PECMD 继续，显示「U盘还原成功」，关窗退出 0。夹具随后以 SHA-256 核对并恢复原版 DiskPart。QCOW2 检查和离线读回确认只剩单个非活动、类型 `0x07` 的 exFAT 分区，从 LBA 63 开始，共 3,141,569 个扇区，根目录为空。另三个磁盘零写入，原成品盘哈希保持一致。 [还原回退](../rust/src/platform/windows/usb.rs) |
| 新制 U 盘的最终布局 | 封闭 EFI 分区后再次只读核验同一目标。数据分区保持原盘符、exFAT 和 MBR 类型 `0x07`，EFI 保持激活、类型 `0xEF` 且无临时盘符。FAT32 由封闭前已经完成的校验保证，封闭后 Windows 可以隐藏文件系统信息。Linux 清单夹具覆盖异常布局。真实 WinPE 的写入、分区读回与固件启动分别见运行记录。 [最终布局校验](../rust/src/platform/windows/usb.rs) |
| 可移动介质的 UEFI 默认路径 | 新制和免格更新在写盘前检查解包内容，复制后读回检查。接受非空的 `BOOTX64.EFI`、`BOOTIA32.EFI` 或 `BOOTAA64.EFI`，文件名大小写兼容。已有 HotPE 的修复识别保留自定义引导文件。临时文件夹具覆盖错误名称、空文件、同名目录和有效文件，实际固件启动待 Windows 环境。 [检查与测试](../rust/src/platform/windows/usb.rs) · [UEFI 规范](https://uefi.org/specs/UEFI/2.11/03_Boot_Manager.html#removable-media-boot-behavior) |
| 更新键盘操作与回退 | 更新弹窗默认聚焦取消，Tab 和反向 Tab 均在弹窗内循环，退出后恢复此前聚焦的搜索框。Linux 键盘回归测试覆盖确认和取消。文件回退测试覆盖失败替换无法另存时仍恢复旧程序，不覆盖并发创建的暂存文件。Windows 原生重启仍待验证。 [键盘测试](../rust/src/controller/integration_tests.rs) · [回退测试](../rust/src/online/update.rs) |
| 壁纸旋转和加载动效 | 壁纸左转在 Rust 中重排像素，沿用 RGB 或 RGBA 存储，预览使用旋转后的尺寸命中和居中。与旧版相同，旋转清除临时缩放，按「适应窗口」或「实际大小」重置显示比例。关闭后恢复原图，JPG 保存始终使用原图。加载环以固定轨道和随时间移动的圆弧绘制。两个 CPU 后端均已在 Linux 实际渲染。 [像素回归测试](../rust/src/main.rs) · [壁纸预览](../rust/ui/wallpaper-preview.slint) · [加载环](../rust/ui/page-controls.slint) |
| 壁纸预览拖动 | 与旧版 Semi 的图像预览对照，已补上按轴限制位移。适应窗口的测试图保持居中，放大后仅在超出窗口的方向平移，抵达边缘后可立即反向。实际鼠标拖动在软件渲染版的 100% 和 125% 缩放、Skia CPU 的 125% 缩放通过。修复前适应窗口的图像会随手势偏移 360 或 400 个物理像素。缩小可恢复居中，Esc 关闭后重新打开恢复预览初始状态。Rust 指针事件测试也覆盖适应窗口的拖动。 [壁纸预览](../rust/ui/wallpaper-preview.slint) · [指针事件测试](../rust/src/controller/integration_tests.rs) |
| 壁纸预览滚轮锚点 | 指针在图像上时，以该图像点为中心滚轮缩放。指针位于留白时，继续以窗口中心缩放。Linux X11 在 100% 和 125% 对照旧版 Semi 的回调与实际原生像素，覆盖离中心的正反向缩放及留白。反向滚轮后，测试标记位置恢复误差不超过 2 个物理像素。 [壁纸预览](../rust/ui/wallpaper-preview.slint) |
| ISO 长文件名 | 当有效 ISO 的文件名已达到文件系统上限时，添加 `.aria2` 或 `.part` 得到的超长文件名视为无对应辅助文件。有效辅助文件继续阻止未完成的下载入库，其他探测错误继续报告。Linux 夹具验证 255 字节文件名的扫描、导出覆盖和源缓存保留。 [本地文件处理](../rust/src/local.rs) · [回归测试](../rust/src/local/tests.rs) |
| ISO 进度和结果 | 复原旧版 32 px 渐隐圆弧、600 ms 周期及状态文字位置，通知框恢复旧版顶部边距、宽度和配色。导出成功和失败均显示 10 秒，失败提示包含旧版重试建议和实际原因。Linux 原生事件验证鼠标和 Enter、忙碌时防止重复点击，以及完成后恢复操作。Skia CPU 和 Slint 软件渲染均验证了圆弧转动。 [进度组件](../rust/ui/pages.slint) · [通知组件](../rust/ui/main.slint) · [回归测试](../rust/src/controller/integration_tests.rs) |
| 通知卡片的鼠标命中 | 通知盖住标题栏时，点击卡片由通知自身接收，搜索框失焦且主窗口保持打开。点击通知关闭键后，原位置恢复窗口操作。冻结旧版和原生窗口通过实际点击对照，软件渲染测 100%，Skia CPU 测 125%。 [通知组件](../rust/ui/main.slint) · [点击测试](../rust/src/controller/integration_tests.rs) |
| 通知悬停与超时 | 每张通知单独计时。新通知从右上角向下叠放，间隔 20 px。鼠标进入卡片或关闭按钮时只暂停该张，移开后重新计满原时长。Linux X11 对照旧版与原生窗口，验证成功通知之后出现失败通知时两张同时可见，关闭一张保留另一张，悬停一张不影响另一张到期。回归夹具覆盖手动关闭、零时长和内容相同的多张通知。 [通知组件](../rust/ui/notification-card.slint) · [时间测试](../rust/src/controller/integration_tests.rs) |
| 折叠侧栏提示和子菜单 | 首页、文档、设置及展开按钮在折叠时恢复悬停名称。先分派子菜单动作，再关闭弹窗，修复点击后停在原页面的问题。Linux X11 在两种 CPU 后端验证提示、收起和安装到 U 盘导航。Rust 指针回归测试通过子菜单实际回调进入 U 盘安装页。 [导航组件](../rust/ui/main.slint) · [指针测试](../rust/src/controller/integration_tests.rs) |
| 侧栏点击后的键盘焦点 | 点击固定侧栏入口会移走标题栏搜索焦点，保留鼠标状态的样式。Linux X11 对照旧版，点击「安装到 U 盘」后继续键入不再改写搜索词，Tab 到「生成 ISO 镜像」，Enter 打开对应页。折叠侧栏的文档和设置也通过同类操作。 [导航组件](../rust/ui/shell-controls.slint) |
| U 盘选择框的 Tab 焦点 | 展开列表并高亮另一磁盘时，Tab 接续页面顺序，到「刷新」后按 Enter 只刷新设备。Shift+Tab 回到前一个控件。Linux X11 在 900×640@100% 与 800×600@125% 验证旧版焦点顺序和原生动作，原生弹出列表会在 Tab 时关闭。方向键加 Enter 仍可主动选择。 [选择框](../rust/ui/page-controls.slint) · [界面回归](../rust/src/controller/integration_tests.rs) |
| 紧凑窗口的选择框弹出方向 | 当下方无法完整显示列表且上方有足够空间时，列表向上打开。Linux X11 在 800×600@125% 与 900×640@100% 复现原先再次点击 U 盘选择框会误选相邻磁盘，修复后在七项夹具中验证原选中项保留，列表仍支持鼠标和键盘选择，并实测多 PE 卷弹窗和设置页。 [选择框](../rust/ui/page-controls.slint) · [界面回归](../rust/src/controller/integration_tests.rs) |
| 多个 PE 安装的目标选择 | 设置中要求选择 PE 卷时，弹窗初始焦点进入选择框。Tab 和 Shift+Tab 在选择框及确认键之间循环，初始 Enter 展开选择框，提交仍须确认。Linux X11 验证正反向循环、Esc、键盘选择、确认及鼠标。原生弹出列表会在 Tab 时关闭。 [卷选择弹窗](../rust/ui/pages.slint) · [界面回归](../rust/src/controller/integration_tests.rs) |
| 顶部搜索的 Enter 组合键 | 冻结旧版及 Linux X11 原生对照确认，Enter 和 Shift+Enter 各提交一次，Ctrl、Alt 或 Meta 加 Enter 时保留输入与焦点。原生复测覆盖继续输入、旁路剪贴板快捷键和侧栏后续 Tab 导航。 [标题栏控件](../rust/ui/main.slint) · [原生事件测试](../rust/src/controller/integration_tests.rs) |
| 侧栏分组和空格操作 | 点击展开侧栏的安装或模块分组后，焦点离开标题栏输入。导航项用 Enter 激活，空格按住及自动重复期间保持当前状态。空格松开时折叠按钮只触发一次，松开前失焦会取消。Linux X11 及 Rust 指针和键盘事件测试覆盖紧凑态安装和模块分组。鼠标移开后，Tab 聚焦分组，Enter 保持焦点和原页面，鼠标悬停后仍可点击进入。展开分组仍支持 Enter 切换。旧版紧凑分组聚焦时约 160 ms 的淡出闪现保留为视觉差异。 [侧栏控件](../rust/ui/shell-controls.slint) · [原生事件测试](../rust/src/controller/integration_tests.rs) |
| U 盘清单刷新反馈 | 刷新时设备选择与操作按钮呈现禁用状态，20 px 渐隐加载动画占据刷新入口。800×600、125% 对照下选择框的禁用边界与旧版一致。Skia 的深色底色仍有一个蓝色通道值的差异。Linux X11 验证刷新期间选择和安装锁定，结束后恢复。修复前后四组空闲画面逐像素一致。 [U 盘页面](../rust/ui/pages.slint) |
| 模块下载列表状态列 | 安装和错误标签恢复右对齐，下载中状态恢复 20 px 渐隐动画与 16 px 百分比。深浅主题在 Linux 100%／125% 的对照中，下载按钮位置与底色一致，状态绘制边缘仍相差 0–2 个物理像素。 [列表组件](../rust/ui/pages.slint) |
| 任务管理长内容 | 模块名和进度文字在窄窗口内换行，任务卡高度随内容增加，完整名称及已下载量和总量可见。800×600、125% 对照中，修复后两行内容的卡片高度与旧版一致，换行位置仍受字体影响。Linux X11 在窗口缩窄及恢复后验证鼠标重试、鼠标取消和 Tab 后 Enter 仍作用于正确任务。原有单行画面逐像素一致。 [任务卡](../rust/ui/pages.slint) · [双缩放快照夹具](../rust/visual/fixtures.json) |
| 模块列表的省略文字提示 | 完整可见的文本不弹出提示。被省略的描述和详情在 240 px 宽的提示中换行。Linux 原生窗口在 100% 和 125% 下用鼠标验证 111 字符样本可读，提示窗口尺寸和样式与旧版样本一致。原生提示跟随指针定位，旧版相对文本定位。 [模块列表组件](../rust/ui/pages.slint) |
| 标题栏模块搜索 | 输入非空且获得焦点或悬停时显示圆形清除入口，Tab 依次进入搜索框、最小化和关闭。Linux X11 在两种 CPU 后端验证悬停、Tab、清除失焦和 Enter。旧版及 Rust 模型回归都覆盖输入草稿、清除后保留结果、再次提交，以及退出后重新进入模块页时恢复默认分类。 [标题栏组件](../rust/ui/main.slint) · [界面测试](../rust/src/controller/integration_tests.rs) |
| 标题栏搜索的剪贴板 | 恢复旧版 `Shift+Insert` 粘贴、`Ctrl+Insert` 复制和 `Shift+Delete` 剪切。Linux X11 操作 Unicode 文本及部分选区，验证只在搜索框内执行，普通复制、Tab 焦点和 Enter 搜索照常工作。 [标题栏组件](../rust/ui/main.slint) |
| 关闭和确认按钮的空格键 | 按住空格显示按下状态，释放后触发一次。按住时用 Tab 移走焦点可以取消本次触发，自动重复不会调用动作。Linux X11 对照固定基线标题栏，并实测 U 盘警告及更新确认的按钮，覆盖 Enter、Esc 和鼠标点击。 [按钮组件](../rust/ui/shell-controls.slint) |
| Linux 窗口调整区 | 原生 Winit 缩放使用 Electron 39.2.4 的 5 逻辑像素边条、16 逻辑像素上角范围和底部两侧不对称命中规则。在 Xfwm 的应用窗口中实测 100% 和 125%，覆盖四边及四角、最小 800×600、标题栏拖动、搜索框选中文字和从搜索框拖向边缘。Xfwm 从应用外部强制全屏时仍会显示角部缩放光标。Windows 命中区单独待验收。 [命中规则和测试](../rust/src/window_frame.rs) |
| Linux 标题栏起拖 | X11 同一段拖动在旧版移动 90×45 物理像素，原生客户端移动 72×36 物理像素，125% 的对照也有起始位移差。鼠标输入以 Slint 原生拖动接管，保留搜索和弹层的输入。 [标题栏](../rust/ui/main.slint) |
| 旧安装标记换行 | 读取 CR、LF 与 CRLF，写入时为已有字段保留原换行，新增字段按 `[information]` 段的相邻行选用换行格式。使用旧版锁定的 INI 解析器验证 CR 夹具能够读取，Linux Rust 回归核对纯 CR 与混合行尾文件的版本、注释和其他段落。 [本地安装标记](../rust/src/local/media.rs) · [数据测试](../rust/src/local/tests.rs) |
| 旧安装标记的引号和空白 | `[information]` 的版本及安装方式支持旧版 `ini@6.0.0` 识别的 Unicode 空白、单引号和 JSON 转义双引号。两种夹具先通过旧解析器，再复现 Rust 修复前的失败。写回保留 UTF-16 编码、原注释及其他非 UTF-8 字节。 [安装标记读取和写回](../rust/src/local/media.rs) · [回归夹具](../rust/src/local/tests.rs) |
| 记事本保存的便携配置 | `config.json` 支持带 BOM 的 UTF-8、UTF-16LE 和 UTF-16BE。保存设置时延续文件编码，并保留运行期间的外部修改及未知字段。测试覆盖代理对字符、原始字节、外部转码和损坏输入，损坏文件会保留。 [配置处理](../rust/src/local.rs) · [回归测试](../rust/src/local/tests.rs) |
| 记事本编辑配置 | 后续保存只合并应用内变更的字段，保留记事本已经写入的其他已知与扩展字段。没有应用内变更时保留现有 JSON 的原始字节。Linux 夹具覆盖多次交叉编辑和保存，应用重启后载入磁盘上的外部编辑。 [配置合并](../rust/src/local.rs) · [回归测试](../rust/src/local/tests.rs) |
| 配置文件符号链接 | 旧 Electron 会跟随 `config.json` 的符号链接保存。先前 Rust 实现会替换链接本身。Linux 回归验证，在资源目录内打开别名后，修改设置仍更新原目标并保留链接；保存期间链接或文件内容变更会报告失败。链接至资源目录外的配置可以读取，改动保存会被拒绝。悬空链接会保留并报告错误。硬链接仍采用现有的原子替换语义。隔离 Wine 10.0 中 `CreateSymbolicLinkW` 返回成功，目录读回却没有链接。Windows 的重解析点操作待实测。 [配置保存](../rust/src/local.rs) · [回归测试](../rust/src/local/tests.rs) |
| aria2 错误文本 | 优先识别 UTF-8，Windows 下按系统 OEM 代码页解码非 UTF-8 输出。Linux 进程输出夹具复现旧版工具 GBK 中文提示乱码，修复后同一输出流的 GBK 错误和 UTF-8 行可正确读取。Windows x64 核心目标检查已通过，待在真实 Windows 上验证系统代码页。 [下载输出](../rust/src/online/download.rs) |
| Windows 工具输出编码 | 磁盘工具和 BCD 结果识别 UTF-16LE、UTF-16BE 和 UTF-8 标记。非 Unicode 输出使用系统 OEM 代码页，无法转换时保留 GBK 回退。Linux 字节夹具与隔离 Wine x64 专项回归覆盖西欧、西里尔、简体中文及异常字节。真实 Windows 各语言环境中的工具输出、BCD 操作和磁盘命令仍待运行验收。 [系统工具解码](../rust/src/platform/windows.rs) |
| aria2 失败诊断 | 保留 `[ERROR]` 及对应的异常信息。Linux 受控进程验证结果摘要出现后仍能读到磁盘空间不足的原因，且失败时不发布最终镜像。 [下载输出](../rust/src/online/download.rs) |
| aria2 取消后的进度 | 收到取消请求后停止上报下载进度，控制器也忽略已经入队的进度事件。离线进程夹具在 33% 取消，验证缓冲的 66% 不更新界面、子进程正常回收，并且仅清理该任务的不完整暂存文件。 [下载输出与测试](../rust/src/online/download.rs) · [事件分派](../rust/src/controller.rs) |
| 系统卸载的失败回退 | 模拟删除 HotPE 启动项后删除内存盘失败，以及两项均删除后的校验失败。回退恢复引用 HotPE 的原显示、一次性引导及工具菜单顺序，并保留内存盘的自定义名称。HotPE 原为默认启动项时重新设回它，其他默认项和未引用 HotPE 的菜单不写入。自定义引导字段可能超出当前回退范围，实际 BCD 写入、回退及双固件引导待 Windows 验证。 [BCD 事务与回归测试](../rust/src/platform/windows/system.rs) |
| HotPE 启动项的归属校验 | 更新和卸载前要求 RAM 磁盘类型、根目录下的 `\HotPE\boot.wim` 和完整内存盘 GUID 对应 HotPE。Linux 清单夹具接受盘符和常见卷别名，拒绝备份后缀、嵌套路径和 GUID 子串。别名及实际 BCD 输出待真实 Windows 核对。 [归属验证](../rust/src/platform/windows/system.rs) |
| Windows 字体回退 | 缺少微软雅黑时选用内置 HarmonyOS Sans，缺少可用的系统通用字体时将其注册为通用回退。缺少 Segoe UI Emoji 时用随程序提供的三个彩色字形渲染首页状态。Wine 10.0 上复现了修复前的 Slint 软件渲染器启动崩溃和首页表情留空。修复后的候选版正常显示彩色表情，并通过窗口启停验证。 [字体选择](../rust/src/main.rs) · [表情字体许可证](../rust/ui/fonts/Noto-Emoji-OFL.txt) |

## 渲染后端对照

默认 `native-ui` 使用 Winit 和 Skia CPU。用 `--no-default-features --features winit-software` 构建 Winit 和 Slint 软件渲染器。单独的 `--no-default-features` 构建核心库。软件渲染构建的 Cargo 依赖图移除了 Skia 的 Rust 封装和原生库。 [构建命令](../rust/README.md#构建与运行)

在 Linux 原生窗口中，两者均显示首页、原生 Markdown、长模块名和弹窗。首页的 900×640 逻辑窗口在 125% 下均实测为 1125×800 像素。Slint 1.19.1 的软件渲染器无法执行先前壁纸和加载环使用的控件旋转。改成 Rust 像素旋转后，用双色测试 JPG 在两个后端和两档缩放下实际点击工具栏左转按钮，逐张检查截图中的色块位置。加载环改用路径坐标后，在两个后端运行同一原生组件，相隔约 290 ms 的帧均显示亮弧向前移动。构建默认值仍为 Skia CPU。 [壁纸旋转](../rust/ui/wallpaper-preview.slint) · [加载动效](../rust/ui/page-controls.slint)

以下测量来自包含旋转修复的同源 Linux release。两个构建均剥离符号，在 Xvfb 的 900×640 原生窗口使用固定数据交替运行三次，取中位数。页面切换测试让首页和帮助页交替出现 80 次，记录客户端进程的 CPU 时间。

| 指标 | Skia CPU | `winit-software` |
| --- | ---: | ---: |
| 可执行文件 | 29.80 MiB | 26.94 MiB |
| 首页常驻内存（RSS） | 34.30 MiB | 28.55 MiB |
| 帮助页常驻内存（RSS） | 36.88 MiB | 30.80 MiB |
| 80 次切换的 CPU 时间 | 310 ms | 360 ms |

两者的页面切换样本区间重叠，Skia CPU 为 300–370 ms，软件版为 310–520 ms。软件版的可执行文件小约 2.86 MiB，首页 RSS 低约 5.75 MiB。Windows 和 WinPE 的运行时占用仍待实测。

### Windows GNU 候选构建

在 Debian 上从迁移源码使用 `winit-software` 构建 `x86_64-pc-windows-gnu` release。使用 Rust 1.100.1、MinGW-w64 12.0.0、GCC POSIX 14.2、Binutils 2.44 和 `-C target-feature=+crt-static`。构建脚本为 GNU Windows 目标调用 MinGW `windres`，用 COFF 格式编译并链接 `windows.rc`。Windows 打包脚本默认使用 Skia CPU，并提供 `-Renderer Software` 参数。

生成的 x64 GUI EXE 包含与源文件一致的权限和 DPI 清单、9 张原版图标。普通导入包含 DirectWrite、DWM、Win32 和系统 TLS。静态扫描未发现浏览器运行时、GNU 动态运行库和延迟 DLL 导入。真实 WinPE 客体的写盘和启动结果见运行记录。完整版 Windows 的原生文件对话框、系统安装、默认 BCD、WebView2 与在线更新仍需实测。 [产物验收脚本](../rust/verify-release.py)

Windows 桌面和 WinPE 的运行条件各自验收。GNU 候选和随包 7-Zip 仍直接导入 `msvcrt.dll`，而微软的 WinPE 应用指南要求静态 CRT。标准 AMD64 WinPE 不能执行 x86 进程，随包的 PE 镜像与 HPM 下载工具 aria2，以及 USB 分区回退所用的 PartAssist 和 PECMD 都是 x86。磁盘扫描优先使用 Windows Storage，清单不可用时通过 SetupAPI 与 Win32 存储 IOCTL 读取。能独立核对启动盘、任务路径和目标盘归属的直连 UEFI USB 场景允许使用原生回退写盘。光盘启动及其它无法核对来源的原生回退场景保持只读。随包工具架构依然影响标准 WinPE 上的可用范围。 [WinPE 应用指南](https://learn.microsoft.com/en-us/windows-hardware/manufacture/desktop/winpe-create-apps) · [WinPE 限制](https://learn.microsoft.com/en-us/windows-hardware/manufacture/desktop/winpe-intro#limitations) · [可选组件](https://learn.microsoft.com/en-us/windows-hardware/manufacture/desktop/winpe-add-packages--optional-components-reference)

| GNU 候选产物 | 字节 | SHA-256 |
| --- | ---: | --- |
| `HotPE_Client.exe` | 41,995,704 | `d76d8101015c26f2a7b77f34d890053797b612f202ca6bba6986dde5d9eb6838` |
| `HotPE_Docs.exe` | 3,651,640 | `8ae9c571dce180bba3a3445967ab87de1058e724c4c56d13ae2467025c2be4b6` |
| `HotPE_Client.7z` | 18,418,846 | `6533f4077d74654b146e4a0f783f50606cd5dd5fee53aed807b8a9f91f838b02` |

文档程序通过 Windows 桌面 Shell 以其用户身份启动。查看器以绝对路径动态加载随包的 WebView2 Loader，启动时使用系统已安装的 WebView2。主程序和查看器的导入表均无需 WebView2 DLL。 [清单](../rust/docs-window.manifest) · [桌面 Shell 启动](../rust/src/docs_window/windows_launcher.rs) · [WebView2 窗口](../rust/src/docs_window/windows.rs)

### i686 GNU 链接验证

使用匹配版本的 Rust i686 GNU 标准库和 Debian 签名索引中的 MinGW i686 工具，在 Linux 将合入 OmniFs 回退之前的源码链接为 `winit-software` release。两个产物均为 i386 PE32 GUI，权限和 DPI 清单与源码一致，主程序 9 张图标通过比对，两个程序均导入 `ShellExecuteExW`。普通与延迟导入表均未发现浏览器或 GNU 动态运行库。相同构建输入也通过了 `i686-pc-windows-msvc --all-targets` 软件渲染编译检查，输入清单 SHA-256 为 `81ab2b0d9e8be38ff9b7b637d24cd7aa9da6674bd30bc10861a518ed846b5f75`。

| i686 GNU 链接产物 | 字节 | SHA-256 |
| --- | ---: | --- |
| `HotPE_Client.exe` | 42,140,728 | `2d61bff45bb0109603810e27a1e8dbccaf22b069d12c00b5939370438c87faf1` |
| `HotPE_Docs.exe` | 3,737,061 | `024b3efc09d155ddc0aa60596d06fb549809281141b1e1e7e95463863ab73569` |

i686 主程序 `9c05e1b3…` 和 `fc4f94c7…` 均从只读介质在官方 AMD64 HotPE 251018 中经 WoW64 实际启动。`fc4f94c7…` 使用 X: RAM 盘夹具工作目录，显示首页并打开设置，从标题栏正常关闭后退出 0，两块虚拟盘写入计数均为零。上表最新链接产物的运行验收仍待完成。

在隔离 Wine 10.0 补齐来自验证过的 Debian 软件包的 i386 Windows 组件后，WoW64 仍在最小探针进入程序前退出。宿主内核未启用 IA32 仿真，ELF32 探针与 Debian i386 加载器均无法执行。真实 32 位 Windows 启动、x86 WebView2 和发行包待验收。当前 7-Zip 与 BOOTICE 等随包程序仍有 x64 二进制，更新器也要求原生更新包架构匹配。
