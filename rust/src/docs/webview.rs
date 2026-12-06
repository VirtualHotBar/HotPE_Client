use super::{DOCS_URL, browser};
use crate::AppWindow;
use ::windows::Win32::Foundation::{HWND as ComWindow, RECT as ComRect};
use ::windows::core::{BOOL, HRESULT, Interface, PCWSTR, PWSTR, w};
use anyhow::{Context, Result, bail, ensure};
use slint::ComponentHandle;
use slint::winit_030::WinitWindowAccessor;
use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::cell::RefCell;
use std::ffi::c_void;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_RELEASE_CHANNELS_STABLE, ICoreWebView2Controller, ICoreWebView2EnvironmentOptions,
    ICoreWebView2NewWindowRequestedEventArgs,
};
use webview2_com::{
    CoTaskMemPWSTR, CoreWebView2EnvironmentOptions, CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, NewWindowRequestedEventHandler,
};
use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE, HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows_sys::Win32::System::LibraryLoader::{
    GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
    LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CreateWindowExW, DefWindowProcW, DispatchMessageW, GWLP_USERDATA, GetMessageW,
    GetWindowLongPtrW, IDC_ARROW, IsWindow, KillTimer, LoadCursorW, MSG, PostMessageW,
    PostQuitMessage, RegisterClassW, SW_HIDE, SW_SHOW, SWP_NOACTIVATE, SWP_NOZORDER, SetTimer,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage, WM_APP, WM_CLOSE, WM_DESTROY,
    WM_NCCREATE, WM_NCDESTROY, WM_TIMER, WNDCLASSW, WS_CHILD, WS_EX_NOPARENTNOTIFY,
};

type EnvironmentFn =
    unsafe extern "system" fn(*const u16, *const u16, *mut c_void, *mut c_void) -> HRESULT;

const APPLY_TIMER: usize = 1;
const STARTUP_TIMER: usize = 2;
const APPLY_INTERVAL_MILLISECONDS: u32 = 16;
const STARTUP_MILLISECONDS: u32 = 12_000;
const ERROR_CLASS_ALREADY_EXISTS: i32 = 1410;

/// Hosts the documentation WebView2 as a child window of the Slint window.
///
/// WebView2 owns its own STA message loop on a dedicated thread. The Slint
/// thread only updates the shared bounds/visibility state, so WebView2 COM
/// callbacks cannot stall the client's event loop.
pub struct DocsWebView {
    host: Option<Host>,
    failed: bool,
    browser_opened: bool,
    fixture: bool,
    loader: PathBuf,
    active: bool,
    shutting_down: bool,
}

impl DocsWebView {
    /// `loader` is the WebView2Loader.dll extracted next to the bundled tools.
    pub fn new(fixture: bool, loader: PathBuf) -> Self {
        Self {
            host: None,
            failed: false,
            browser_opened: false,
            fixture,
            loader,
            active: false,
            shutting_down: false,
        }
    }

    pub fn sync(&mut self, ui: &AppWindow) {
        if self.fixture || self.shutting_down {
            return;
        }
        let active = ui.get_active_page() == "Docs";
        if active && !self.active {
            // Give a transient WebView2 failure another chance when the user re-enters Docs.
            self.failed = false;
            self.browser_opened = false;
        }
        self.active = active;
        self.poll();
        if self.failed {
            return;
        }

        let visible = active && !ui.get_docs_view_obscured();
        let bounds = view_bounds(ui);

        if self.host.is_none() {
            if !active || bounds.width <= 0 || bounds.height <= 0 {
                return;
            }
            let Some(parent) = window_handle(ui) else {
                return;
            };
            match Host::start(parent, bounds, visible, self.loader.clone()) {
                Ok(host) => self.host = Some(host),
                Err(error) => {
                    self.fail(&error);
                    return;
                }
            }
        }

        if let Some(host) = self.host.as_ref() {
            let mut state = host.state();
            state.visible = visible;
            if active && bounds.width > 0 && bounds.height > 0 {
                state.bounds = bounds;
            }
        }
        self.poll();
    }

    pub fn shutdown(&mut self) {
        self.shutting_down = true;
        if let Some(mut host) = self.host.take() {
            host.shutdown();
        }
    }

    fn poll(&mut self) {
        let Some(host) = self.host.as_mut() else {
            return;
        };
        let mut failure = None;
        loop {
            match host.status.try_recv() {
                Ok(Status::Ready) => host.ready = true,
                Ok(Status::Failed(error)) => {
                    failure = Some(error);
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    if !host.ready {
                        failure = Some("文档 WebView 线程提前结束".into());
                    }
                    break;
                }
            }
        }
        if let Some(error) = failure {
            self.stop_host();
            self.failed = true;
            self.open_browser_fallback(&error);
        }
    }

    fn fail(&mut self, error: &anyhow::Error) {
        self.stop_host();
        self.failed = true;
        self.open_browser_fallback(&format!("{error:#}"));
    }

    fn stop_host(&mut self) {
        if let Some(mut host) = self.host.take() {
            host.shutdown();
        }
    }

    fn open_browser_fallback(&mut self, reason: &str) {
        if self.browser_opened {
            return;
        }
        self.browser_opened = true;
        eprintln!("文档 WebView2 不可用，改用默认浏览器: {reason}");
        std::thread::spawn(move || {
            if let Err(error) = browser::open_browser(DOCS_URL) {
                rfd::MessageDialog::new()
                    .set_title("HotPE 文档")
                    .set_description(format!(
                        "系统 WebView2 不可用，且默认浏览器打开失败：{error:#}"
                    ))
                    .set_level(rfd::MessageLevel::Error)
                    .show();
            }
        });
    }
}

impl Drop for DocsWebView {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct Host {
    state: Arc<Mutex<ViewState>>,
    status: Receiver<Status>,
    done: Receiver<()>,
    thread: Option<std::thread::JoinHandle<()>>,
    profile: tempfile::TempDir,
    ready: bool,
    shutting_down: bool,
}

impl Host {
    fn start(parent: isize, bounds: ViewBounds, visible: bool, loader: PathBuf) -> Result<Self> {
        let prefix = format!("HotPE-docs-{}-", std::process::id());
        let profile = tempfile::Builder::new()
            .prefix(&prefix)
            .tempdir()
            .context("无法准备文档视图的临时目录。")?;
        let profile_path = profile.path().to_owned();
        let state = Arc::new(Mutex::new(ViewState {
            bounds,
            visible,
            closed: false,
            hwnd: 0,
        }));
        let (sender, status) = channel();
        let (done_sender, done) = channel();
        let thread_state = Arc::clone(&state);
        let thread = std::thread::Builder::new()
            .name("HotPE docs WebView2".into())
            .spawn(move || {
                let reporter = sender.clone();
                if let Err(error) = run_host(parent, &thread_state, loader, profile_path, sender) {
                    let _ = reporter.send(Status::Failed(format!("{error:#}")));
                }
                let _ = done_sender.send(());
            })
            .context("无法启动文档 WebView 线程")?;
        Ok(Self {
            state,
            status,
            done,
            thread: Some(thread),
            profile,
            ready: false,
            shutting_down: false,
        })
    }

    fn state(&self) -> MutexGuard<'_, ViewState> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn shutdown(&mut self) {
        if self.shutting_down {
            return;
        }
        self.shutting_down = true;
        let mut state = self.state();
        state.closed = true;
        let hwnd = state.hwnd;
        drop(state);
        if hwnd != 0 {
            // SAFETY: Posting to a destroyed window fails harmlessly.
            unsafe { PostMessageW(hwnd as HWND, WM_CLOSE, 0, 0) };
        }
        match self.done.recv_timeout(Duration::from_secs(5)) {
            Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                if let Some(thread) = self.thread.take()
                    && thread.join().is_err()
                {
                    eprintln!("文档 WebView 线程异常结束");
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                // Do not stall the client exit forever if WebView2 or a COM call is stuck.
                // The detached thread and its loader directory are reclaimed at process exit.
                eprintln!("文档 WebView 线程在 5 秒内未结束，跳过清理");
                return;
            }
        }
        // The browser process releases its profile files shortly after the controller closes.
        for attempt in 0..50 {
            match std::fs::remove_dir_all(self.profile.path()) {
                Ok(()) => break,
                Err(error) if error.kind() == io::ErrorKind::NotFound => break,
                Err(error) if attempt == 49 => {
                    eprintln!(
                        "无法清理文档 WebView 临时目录 {}: {error}",
                        self.profile.path().display()
                    );
                }
                Err(_) => std::thread::sleep(Duration::from_millis(100)),
            }
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct ViewBounds {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

#[derive(Clone, Copy)]
struct ViewState {
    bounds: ViewBounds,
    visible: bool,
    closed: bool,
    hwnd: isize,
}

struct HostContext {
    state: Arc<Mutex<ViewState>>,
    controller: RefCell<Option<ICoreWebView2Controller>>,
    applied: RefCell<Option<(ViewBounds, bool)>>,
}

struct HostWindow {
    handle: HWND,
    context: Rc<HostContext>,
}

impl HostWindow {
    fn new(parent: HWND, context: Rc<HostContext>) -> Result<Self> {
        let bounds = context
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .bounds;
        let mut window = Self {
            handle: null_mut(),
            context,
        };
        // SAFETY: The class, title and pointer are valid for the duration of the call. The
        // context pointer stays alive through the HostWindow's Rc until the HWND is destroyed.
        unsafe {
            let instance = GetModuleHandleW(std::ptr::null());
            if instance.is_null() {
                return Err(io::Error::last_os_error()).context("无法定位文档 WebView 所属程序。");
            }
            let class = w!("HotPE.Docs.WebView2Host");
            let attributes = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                lpszClassName: class.0,
                hInstance: instance,
                hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                ..Default::default()
            };
            if RegisterClassW(&attributes) == 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(ERROR_CLASS_ALREADY_EXISTS) {
                    return Err(error).context("无法注册文档 WebView 窗口。");
                }
            }
            // Suppress WM_PARENTNOTIFY: the Slint thread may already be joining this thread on
            // shutdown, and CreateWindowExW would otherwise block on the parent message loop.
            window.handle = CreateWindowExW(
                WS_EX_NOPARENTNOTIFY,
                class.0,
                w!("HotPE Docs").0,
                WS_CHILD,
                bounds.x,
                bounds.y,
                bounds.width.max(0),
                bounds.height.max(0),
                parent,
                null_mut(),
                instance,
                Rc::as_ptr(&window.context).cast_mut().cast(),
            );
            if window.handle.is_null() {
                return Err(io::Error::last_os_error()).context("无法创建文档 WebView 窗口。");
            }
            window
                .context
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .hwnd = window.handle as isize;
        }
        Ok(window)
    }
}

impl Drop for HostWindow {
    fn drop(&mut self) {
        close_controller(&self.context);
        // Never destroy the child window here: the client thread may already be joining this
        // thread, and DestroyWindow would synchronously send WM_PARENTNOTIFY to the blocked
        // Slint thread. Hiding it is enough; the OS destroys it with the parent or process.
        // SAFETY: A live window handle belongs to this thread.
        unsafe {
            if IsWindow(self.handle) != 0 {
                KillTimer(self.handle, APPLY_TIMER);
                // The window outlives HostContext until thread exit; drop the raw context pointer
                // first so no later window message can dereference freed memory.
                SetWindowLongPtrW(self.handle, GWLP_USERDATA, 0);
                ShowWindow(self.handle, SW_HIDE);
            }
        }
    }
}

fn run_host(
    parent: isize,
    state: &Arc<Mutex<ViewState>>,
    loader_path: PathBuf,
    profile: PathBuf,
    status: Sender<Status>,
) -> Result<()> {
    let _apartment = Apartment::enter()?;
    let loader = Loader::load(&loader_path)?;
    let init = loader.function;
    let context = Rc::new(HostContext {
        state: Arc::clone(state),
        controller: RefCell::new(None),
        applied: RefCell::new(None),
    });
    if closed(state) {
        return Ok(());
    }
    let window = HostWindow::new(parent as HWND, Rc::clone(&context))?;
    if closed(state) {
        return Ok(());
    }
    let timer = StartupTimer::new(window.handle)?;

    let options = CoreWebView2EnvironmentOptions::default();
    // SAFETY: Only this STA thread can access the options before they are passed to WebView2.
    unsafe { options.set_release_channels(COREWEBVIEW2_RELEASE_CHANNELS_STABLE) };
    let options: ICoreWebView2EnvironmentOptions = options.into();
    let host_handle = window.handle;
    let (environment_ready, environment) = channel();
    let handler =
        CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |status, value| {
            let result = status
                .context("系统 WebView2 运行时不可用。")
                .and_then(|()| value.context("系统 WebView2 没有返回环境。"));
            let _ = environment_ready.send(result);
            wake(host_handle);
            Ok(())
        }));
    let profile_path = wide_path(&profile);
    // SAFETY: The data-directory buffer and COM interfaces remain valid during the call.
    // A null browser folder selects a locally installed runtime.
    unsafe {
        init(
            std::ptr::null(),
            profile_path.as_ptr(),
            options.as_raw(),
            handler.as_raw(),
        )
        .ok()
    }
    .context("无法初始化系统 WebView2。")?;
    let environment = timer.wait(environment)?;
    if closed(state) {
        return Ok(());
    }

    let (controller_ready, controller) = channel();
    let handler =
        CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |status, value| {
            let result = status
                .context("无法创建系统 WebView2 控件。")
                .and_then(|()| value.context("系统 WebView2 没有返回控制器。"));
            let _ = controller_ready.send(result);
            wake(host_handle);
            Ok(())
        }));
    // SAFETY: The parent HWND is live in this thread and the handler implements the interface.
    unsafe { environment.CreateCoreWebView2Controller(ComWindow(window.handle), &handler) }
        .context("无法创建系统 WebView2 控件。")?;
    let controller = timer.wait(controller)?;
    *context.controller.borrow_mut() = Some(controller.clone());
    drop(timer);
    if closed(state) {
        return Ok(());
    }

    let url: Vec<u16> = DOCS_URL.encode_utf16().chain([0]).collect();
    // SAFETY: The WebView2 objects belong to this STA and the URL buffer is NUL-terminated.
    unsafe {
        let webview = controller.CoreWebView2()?;
        let settings = webview.Settings()?;
        settings.SetAreHostObjectsAllowed(false)?;
        settings.SetIsWebMessageEnabled(false)?;
        settings.SetAreDevToolsEnabled(false)?;
        let mut new_window_token = 0;
        let new_window =
            NewWindowRequestedEventHandler::create(Box::new(|_, args| handle_new_window(args)));
        webview.add_NewWindowRequested(&new_window, &mut new_window_token)?;
        controller.SetIsVisible(false)?;
        webview.Navigate(PCWSTR(url.as_ptr()))?;
    }
    apply(&context);
    // SAFETY: The timer belongs to the live host window. Its callback only updates bounds.
    if unsafe {
        SetTimer(
            window.handle,
            APPLY_TIMER,
            APPLY_INTERVAL_MILLISECONDS,
            None,
        )
    } == 0
    {
        return Err(io::Error::last_os_error()).context("无法建立文档 WebView 的布局计时器。");
    }
    let _ = status.send(Status::Ready);

    while let Some(message) = next_message()? {
        dispatch(&message);
    }
    // Keep the loader mapped for the whole WebView session, then release it before the thread
    // exits so the temporary tools directory can be removed.
    drop(loader);
    Ok(())
}

fn handle_new_window(
    args: Option<ICoreWebView2NewWindowRequestedEventArgs>,
) -> ::windows::core::Result<()> {
    let Some(args) = args else {
        return Ok(());
    };
    let mut user_initiated = BOOL::default();
    // SAFETY: The event args belong to this STA. Mark the event handled before inspecting it
    // because WebView2 otherwise creates its own popup when no replacement window is supplied.
    unsafe {
        args.SetHandled(true)?;
        args.IsUserInitiated(&mut user_initiated)?;
    }
    if !user_initiated.as_bool() {
        return Ok(());
    }

    let mut uri = PWSTR::null();
    // SAFETY: On success, the URI is a NUL-terminated COM allocation. Keep ownership even if
    // the getter fails, in case it returned an allocated pointer.
    let result = unsafe { args.Uri(&mut uri) };
    let _uri_buffer = CoTaskMemPWSTR::from(uri);
    result?;
    if uri.is_null() {
        return Ok(());
    }
    // SAFETY: The URI pointer remains valid until the COM allocation is released.
    if let Ok(url) = unsafe { uri.to_string() } {
        let _ = std::thread::Builder::new()
            .name("HotPE Docs browser".into())
            .spawn(move || {
                let _ = browser::open_browser(&url);
            });
    }
    Ok(())
}

fn apply(context: &HostContext) {
    let state = *context
        .state
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let bounds = state.bounds;
    let visible = state.visible && !state.closed && bounds.width > 0 && bounds.height > 0;
    let Some(controller) = context.controller.borrow().clone() else {
        return;
    };
    let mut applied = context.applied.borrow_mut();
    if *applied == Some((bounds, visible)) {
        return;
    }
    *applied = Some((bounds, visible));

    let window = state.hwnd as HWND;
    if !window.is_null() {
        // SAFETY: The host window belongs to this thread and the rectangle comes from the
        // Slint layout converted to physical pixels by the client thread.
        unsafe {
            SetWindowPos(
                window,
                null_mut(),
                bounds.x,
                bounds.y,
                bounds.width.max(0),
                bounds.height.max(0),
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
        }
    }
    // SAFETY: The controller is accessed on the STA that created it.
    unsafe {
        let _ = controller.SetBounds(ComRect {
            left: 0,
            top: 0,
            right: bounds.width.max(0),
            bottom: bounds.height.max(0),
        });
        let _ = controller.SetIsVisible(visible);
        // The host HWND moved or resized; let WebView2 update its input and popup coordinates.
        let _ = controller.NotifyParentWindowPositionChanged();
        if !window.is_null() {
            ShowWindow(window, if visible { SW_SHOW } else { SW_HIDE });
        }
    }
}

/// Keeps WebView2Loader.dll mapped for the whole WebView session. WebView2 creates objects
/// through loader exports after environment creation, so unloading early is unsafe.
struct Loader {
    module: HMODULE,
    function: EnvironmentFn,
}

impl Loader {
    fn load(loader: &Path) -> Result<Self> {
        ensure!(
            loader.is_file(),
            "缺少 WebView2Loader.dll（{}）",
            loader.display()
        );
        let path = wide_path(loader);
        // SAFETY: The path is absolute and NUL-terminated. Dependency searches are restricted
        // to the loader's directory and System32.
        let module = unsafe {
            LoadLibraryExW(
                path.as_ptr(),
                null_mut(),
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if module.is_null() {
            return Err(io::Error::last_os_error()).context("无法加载 WebView2Loader.dll。");
        }
        // SAFETY: The module is live and the export name is a NUL-terminated C string.
        let function = unsafe {
            GetProcAddress(
                module,
                c"CreateCoreWebView2EnvironmentWithOptions".as_ptr().cast(),
            )
        };
        let Some(function) = function else {
            let error = io::Error::last_os_error();
            // SAFETY: This releases the sole reference acquired above.
            unsafe { FreeLibrary(module) };
            return Err(error).context("WebView2Loader.dll 缺少环境入口。");
        };
        // SAFETY: This is the official loader export's ABI.
        Ok(Self {
            module,
            function: unsafe {
                std::mem::transmute::<unsafe extern "system" fn() -> isize, EnvironmentFn>(function)
            },
        })
    }
}

impl Drop for Loader {
    fn drop(&mut self) {
        // SAFETY: This releases the module loaded by `Loader::load`. Environment creation has
        // completed and no call through `function` remains.
        unsafe { FreeLibrary(self.module) };
    }
}

fn wide_path(path: &std::path::Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

fn closed(state: &Arc<Mutex<ViewState>>) -> bool {
    state
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .closed
}

fn close_controller(context: &HostContext) {
    let controller = context
        .controller
        .try_borrow_mut()
        .ok()
        .and_then(|mut slot| slot.take());
    if let Some(controller) = controller {
        // SAFETY: The controller is closed on the same STA that created it.
        let _ = unsafe { controller.Close() };
    }
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: Win32 supplies the CREATESTRUCT for WM_NCCREATE. The user data points to the
    // HostContext owned by HostWindow until WM_NCDESTROY.
    unsafe {
        if message == WM_NCCREATE {
            let creation = &*(lparam as *const CREATESTRUCTW);
            SetWindowLongPtrW(window, GWLP_USERDATA, creation.lpCreateParams as _);
        }
        let context = (GetWindowLongPtrW(window, GWLP_USERDATA) as *const HostContext).as_ref();
        match message {
            WM_TIMER if wparam == APPLY_TIMER => {
                if let Some(context) = context {
                    apply(context);
                }
                return 0;
            }
            WM_CLOSE => {
                if let Some(context) = context {
                    close_controller(context);
                }
                // Do not destroy the window while the client thread is waiting in join.
                PostQuitMessage(0);
                return 0;
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                return 0;
            }
            WM_NCDESTROY => {
                SetWindowLongPtrW(window, GWLP_USERDATA, 0);
            }
            _ => {}
        }
        DefWindowProcW(window, message, wparam, lparam)
    }
}

struct Apartment;

impl Apartment {
    fn enter() -> Result<Self> {
        // SAFETY: This initializes COM on the WebView thread with reserved pointer null.
        HRESULT(unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) })
            .ok()
            .context("无法初始化文档 WebView 的 COM 线程。")?;
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: This pairs with the successful initialization on the same thread.
        unsafe { CoUninitialize() }
    }
}

struct StartupTimer {
    window: HWND,
    deadline: Instant,
}

impl StartupTimer {
    fn new(window: HWND) -> Result<Self> {
        // SAFETY: The timer is tied to a live window and reports via WM_TIMER.
        if unsafe { SetTimer(window, STARTUP_TIMER, STARTUP_MILLISECONDS, None) } == 0 {
            return Err(io::Error::last_os_error()).context("无法为系统 WebView2 建立启动计时器。");
        }
        Ok(Self {
            window,
            deadline: Instant::now() + Duration::from_millis(u64::from(STARTUP_MILLISECONDS)),
        })
    }

    fn wait<T>(&self, ready: Receiver<Result<T>>) -> Result<T> {
        loop {
            ensure!(Instant::now() < self.deadline, "系统 WebView2 启动超时。");
            match ready.try_recv() {
                Ok(result) => return result,
                Err(TryRecvError::Disconnected) => bail!("系统 WebView2 启动已中断。"),
                Err(TryRecvError::Empty) => {}
            }
            let message = next_message()?.context("文档 WebView 在启动期间关闭。")?;
            if message.hwnd == self.window
                && message.message == WM_TIMER
                && message.wParam == STARTUP_TIMER
            {
                bail!("系统 WebView2 启动超时。");
            }
            dispatch(&message);
        }
    }
}

impl Drop for StartupTimer {
    fn drop(&mut self) {
        // SAFETY: The ID is only used for our window. Destruction also cancels its timers.
        unsafe { KillTimer(self.window, STARTUP_TIMER) };
    }
}

fn next_message() -> Result<Option<MSG>> {
    let mut message = MSG::default();
    // SAFETY: Storage is writable; a null HWND reads the whole STA message queue.
    match unsafe { GetMessageW(&mut message, null_mut(), 0, 0) } {
        -1 => Err(io::Error::last_os_error()).context("无法读取文档 WebView 消息。"),
        0 => Ok(None),
        _ => Ok(Some(message)),
    }
}

fn dispatch(message: &MSG) {
    // SAFETY: This message was retrieved from the current UI thread by GetMessageW.
    unsafe {
        TranslateMessage(message);
        DispatchMessageW(message);
    }
}

fn wake(window: HWND) {
    // SAFETY: A private message wakes GetMessageW if COM completed while it was blocked.
    // Posting to a closed window fails harmlessly.
    unsafe { PostMessageW(window, WM_APP, 0, 0) };
}

fn window_handle(ui: &AppWindow) -> Option<isize> {
    ui.window()
        .with_winit_window(|window| {
            window
                .window_handle()
                .ok()
                .and_then(|handle| match handle.as_raw() {
                    RawWindowHandle::Win32(handle) => Some(handle.hwnd.get()),
                    _ => None,
                })
        })
        .flatten()
}

fn view_bounds(ui: &AppWindow) -> ViewBounds {
    let scale = f64::from(ui.window().scale_factor());
    let physical = |value: f32| {
        (f64::from(value) * scale)
            .round()
            .clamp(0.0, f64::from(i32::MAX)) as i32
    };
    ViewBounds {
        x: physical(ui.get_docs_view_x()),
        y: physical(ui.get_docs_view_y()),
        width: physical(ui.get_docs_view_width()),
        height: physical(ui.get_docs_view_height()),
    }
}

enum Status {
    Ready,
    Failed(String),
}
