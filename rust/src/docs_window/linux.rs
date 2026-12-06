use anyhow::{Context, Result, bail, ensure};
use libloading::Library;
use std::{
    cell::Cell,
    ffi::{CStr, CString, c_char, c_int, c_uint, c_ulong, c_void},
    io::{self, Write},
    marker::PhantomData,
    ptr::{self, NonNull},
};

type Object = *mut c_void;
type WidgetFn = unsafe extern "C" fn(Object);
type MainFn = unsafe extern "C" fn();
type Callback = unsafe extern "C" fn();
type DestroyCallback = unsafe extern "C" fn(Object, Object);
type EventCallback = unsafe extern "C" fn(Object, c_int, Object);
type CreateCallback = unsafe extern "C" fn(Object, Object, Object) -> Object;
type LoadFailedCallback =
    unsafe extern "C" fn(Object, c_int, *const c_char, Object, Object) -> c_int;
type SourceCallback = unsafe extern "C" fn(Object) -> c_int;
type ConnectSignal = unsafe extern "C" fn(
    Object,
    *const c_char,
    Callback,
    Object,
    Option<DestroyCallback>,
    c_int,
) -> c_ulong;

struct Api {
    init_check: unsafe extern "C" fn(*mut c_int, *mut *mut *mut c_char) -> c_int,
    window_new: unsafe extern "C" fn(c_int) -> Object,
    set_title: unsafe extern "C" fn(Object, *const c_char),
    set_size: unsafe extern "C" fn(Object, c_int, c_int),
    container_add: unsafe extern "C" fn(Object, Object),
    show_all: WidgetFn,
    destroy: WidgetFn,
    main: MainFn,
    quit: MainFn,
    context_new: unsafe extern "C" fn() -> Object,
    view_new: unsafe extern "C" fn(Object) -> Object,
    load_uri: unsafe extern "C" fn(Object, *const c_char),
    navigation_type: unsafe extern "C" fn(Object) -> c_int,
    navigation_is_user_gesture: unsafe extern "C" fn(Object) -> c_int,
    navigation_request: unsafe extern "C" fn(Object) -> Object,
    request_uri: unsafe extern "C" fn(Object) -> *const c_char,
    ref_sink: unsafe extern "C" fn(Object) -> Object,
    unref: WidgetFn,
    connect: ConnectSignal,
    is_connected: unsafe extern "C" fn(Object, c_ulong) -> c_int,
    disconnect: unsafe extern "C" fn(Object, c_ulong),
    timeout_add: unsafe extern "C" fn(c_uint, SourceCallback, Object) -> c_uint,
    source_remove: unsafe extern "C" fn(c_uint) -> c_int,
    _libraries: [Library; 4],
}

const STARTUP_MILLISECONDS: c_uint = 12_000;

impl Api {
    fn load() -> Result<Self> {
        // These are the system GTK3, GLib, GObject, and WebKitGTK ABI sonames.
        unsafe {
            let gtk = Library::new("libgtk-3.so.0").context("找不到系统 GTK3")?;
            let glib = Library::new("libglib-2.0.so.0").context("找不到系统 GLib")?;
            let gobject = Library::new("libgobject-2.0.so.0").context("找不到系统 GObject")?;
            let webkit = Library::new("libwebkit2gtk-4.1.so.0")
                .or_else(|_| Library::new("libwebkit2gtk-4.0.so.37"))
                .context("找不到系统 WebKitGTK 4.1 或 4.0")?;
            Ok(Self {
                init_check: symbol(&gtk, c"gtk_init_check")?,
                window_new: symbol(&gtk, c"gtk_window_new")?,
                set_title: symbol(&gtk, c"gtk_window_set_title")?,
                set_size: symbol(&gtk, c"gtk_window_set_default_size")?,
                container_add: symbol(&gtk, c"gtk_container_add")?,
                show_all: symbol(&gtk, c"gtk_widget_show_all")?,
                destroy: symbol(&gtk, c"gtk_widget_destroy")?,
                main: symbol(&gtk, c"gtk_main")?,
                quit: symbol(&gtk, c"gtk_main_quit")?,
                context_new: symbol(&webkit, c"webkit_web_context_new_ephemeral")?,
                view_new: symbol(&webkit, c"webkit_web_view_new_with_context")?,
                load_uri: symbol(&webkit, c"webkit_web_view_load_uri")?,
                navigation_type: symbol(&webkit, c"webkit_navigation_action_get_navigation_type")?,
                navigation_is_user_gesture: symbol(
                    &webkit,
                    c"webkit_navigation_action_is_user_gesture",
                )?,
                navigation_request: symbol(&webkit, c"webkit_navigation_action_get_request")?,
                request_uri: symbol(&webkit, c"webkit_uri_request_get_uri")?,
                ref_sink: symbol(&gobject, c"g_object_ref_sink")?,
                unref: symbol(&gobject, c"g_object_unref")?,
                connect: symbol(&gobject, c"g_signal_connect_data")?,
                is_connected: symbol(&gobject, c"g_signal_handler_is_connected")?,
                disconnect: symbol(&gobject, c"g_signal_handler_disconnect")?,
                timeout_add: symbol(&glib, c"g_timeout_add")?,
                source_remove: symbol(&glib, c"g_source_remove")?,
                _libraries: [gtk, glib, gobject, webkit],
            })
        }
    }
}

unsafe fn symbol<T: Copy>(library: &Library, name: &CStr) -> Result<T> {
    // Each caller supplies the signature from the corresponding C API.
    unsafe { library.get(name.to_bytes_with_nul()) }
        .map(|entry| *entry)
        .with_context(|| format!("缺少系统组件接口 {}", name.to_string_lossy()))
}

struct OwnedObject<'a> {
    pointer: NonNull<c_void>,
    api: &'a Api,
    destroy_widget: bool,
}

impl OwnedObject<'_> {
    fn as_ptr(&self) -> Object {
        self.pointer.as_ptr()
    }
}

impl Drop for OwnedObject<'_> {
    fn drop(&mut self) {
        // The top-level window has a GTK-owned reference until it is destroyed.
        // An explicit reference keeps both widgets valid throughout signal cleanup.
        unsafe {
            if self.destroy_widget {
                (self.api.destroy)(self.as_ptr());
            }
            (self.api.unref)(self.as_ptr());
        }
    }
}

struct Signal<'a> {
    object: &'a OwnedObject<'a>,
    _state: PhantomData<&'a State>,
    id: c_ulong,
}

impl<'a> Signal<'a> {
    fn connect(
        object: &'a OwnedObject<'a>,
        name: &CStr,
        callback: Callback,
        state: &'a State,
    ) -> Result<Self> {
        // The guard disconnects the callback before either its object or state can go away.
        let id = unsafe {
            (object.api.connect)(
                object.as_ptr(),
                name.as_ptr(),
                callback,
                ptr::from_ref(state).cast_mut().cast(),
                None,
                0,
            )
        };
        ensure!(
            id != 0,
            "无法连接系统文档窗口事件 {}",
            name.to_string_lossy()
        );
        Ok(Self {
            object,
            _state: PhantomData,
            id,
        })
    }
}

impl Drop for Signal<'_> {
    fn drop(&mut self) {
        let api = self.object.api;
        let object = self.object.as_ptr();
        // GTK may already have disposed of the signal during widget destruction.
        unsafe {
            if (api.is_connected)(object, self.id) != 0 {
                (api.disconnect)(object, self.id);
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Startup {
    Waiting,
    Ready,
    Failed,
    TimedOut,
}

struct State {
    api: &'static Api,
    running: Cell<bool>,
    closed: Cell<bool>,
    startup: Cell<Startup>,
}

impl State {
    fn run(&self) {
        self.running.set(true);
        // This is the helper's GTK main thread, after successful GTK initialization.
        unsafe { (self.api.main)() };
        self.running.set(false);
    }

    fn stop(&self) {
        if self.running.get() {
            // GTK is initialized and this callback is on its active main thread.
            unsafe { (self.api.quit)() };
        }
    }

    fn finish_startup(&self, outcome: Startup) -> bool {
        if self.closed.get() || self.startup.get() != Startup::Waiting {
            return false;
        }
        self.startup.set(outcome);
        self.stop();
        true
    }
}

unsafe extern "C" fn destroyed(_: Object, data: Object) {
    // Signal guards keep the shared, main-thread state live during delivery.
    let state = unsafe { &*data.cast::<State>() };
    state.closed.set(true);
    state.stop();
}

unsafe extern "C" fn load_changed(_: Object, event: c_int, data: Object) {
    let state = unsafe { &*data.cast::<State>() };
    const WEBKIT_LOAD_FINISHED: c_int = 3;
    if event == WEBKIT_LOAD_FINISHED {
        state.finish_startup(Startup::Ready);
    }
}

unsafe extern "C" fn load_failed(
    _: Object,
    _: c_int,
    _: *const c_char,
    _: Object,
    data: Object,
) -> c_int {
    let state = unsafe { &*data.cast::<State>() };
    // Keep WebKit's normal error UI for the official page after the probe succeeds.
    c_int::from(state.finish_startup(Startup::Failed))
}

unsafe extern "C" fn web_process_terminated(_: Object, _: c_int, data: Object) {
    let state = unsafe { &*data.cast::<State>() };
    state.finish_startup(Startup::Failed);
}

unsafe extern "C" fn create_web_view(_: Object, action: Object, data: Object) -> Object {
    let state = unsafe { &*data.cast::<State>() };
    if !state.closed.get()
        && state.startup.get() == Startup::Ready
        && let Some(uri) = unsafe { user_requested_link(state.api, action) }
    {
        // The opener runs outside GTK's signal handler and owns its copied URI.
        let opened = std::thread::Builder::new().spawn(move || {
            if let Err(error) = super::fallback::open_browser(&uri) {
                let _ = writeln!(io::stderr().lock(), "无法打开文档链接：{error:#}");
            }
        });
        if let Err(error) = opened {
            let _ = writeln!(io::stderr().lock(), "无法启动文档链接处理线程：{error:#}");
        }
    }
    // GTK owns the current window. No additional embedded view is needed.
    ptr::null_mut()
}

unsafe fn user_requested_link(api: &Api, action: Object) -> Option<String> {
    let action = NonNull::new(action)?;
    const WEBKIT_NAVIGATION_TYPE_LINK_CLICKED: c_int = 0;
    // WebKit owns the action, request, and URI until the create signal returns.
    unsafe {
        if (api.navigation_type)(action.as_ptr()) != WEBKIT_NAVIGATION_TYPE_LINK_CLICKED
            || (api.navigation_is_user_gesture)(action.as_ptr()) == 0
        {
            return None;
        }
        let request = NonNull::new((api.navigation_request)(action.as_ptr()))?;
        let uri = (api.request_uri)(request.as_ptr());
        if uri.is_null() {
            return None;
        }
        CStr::from_ptr(uri).to_str().ok().map(str::to_owned)
    }
}

unsafe extern "C" fn startup_timeout(data: Object) -> c_int {
    let state = unsafe { &*data.cast::<State>() };
    state.finish_startup(Startup::TimedOut);
    // The caller removes this source as soon as the readiness loop returns.
    1
}

pub(super) fn show_with_ready(url: &str, on_ready: impl FnOnce() -> Result<()>) -> Result<()> {
    let url = CString::new(url).context("文档网址无效")?;
    // This one-shot helper owns the GUI main thread. Keep native libraries mapped
    // until process exit because GTK and WebKit register types and worker callbacks.
    let api = Box::leak(Box::new(Api::load()?));
    // These C constructors run on the helper's main thread, following GTK initialization.
    let (window, context, view) = unsafe {
        ensure!(
            (api.init_check)(ptr::null_mut(), ptr::null_mut()) != 0,
            "无法打开系统文档窗口的图形显示"
        );
        const GTK_WINDOW_TOPLEVEL: c_int = 0;
        let pointer =
            NonNull::new((api.window_new)(GTK_WINDOW_TOPLEVEL)).context("无法创建 GTK 文档窗口")?;
        (api.ref_sink)(pointer.as_ptr());
        let window = OwnedObject {
            pointer,
            api,
            destroy_widget: true,
        };
        let pointer = NonNull::new((api.context_new)()).context("无法创建 WebKitGTK 文档上下文")?;
        let context = OwnedObject {
            pointer,
            api,
            destroy_widget: false,
        };
        let pointer = NonNull::new((api.view_new)(context.as_ptr()))
            .context("无法创建 WebKitGTK 文档视图")?;
        (api.ref_sink)(pointer.as_ptr());
        let view = OwnedObject {
            pointer,
            api,
            destroy_widget: false,
        };
        (window, context, view)
    };
    let state = State {
        api,
        running: Cell::new(false),
        closed: Cell::new(false),
        startup: Cell::new(Startup::Waiting),
    };
    // GObject accepts an erased function pointer and invokes each with its signal ABI.
    let handlers = unsafe {
        [
            Signal::connect(
                &window,
                c"destroy",
                std::mem::transmute::<DestroyCallback, Callback>(destroyed),
                &state,
            )?,
            Signal::connect(
                &view,
                c"load-changed",
                std::mem::transmute::<EventCallback, Callback>(load_changed),
                &state,
            )?,
            Signal::connect(
                &view,
                c"load-failed",
                std::mem::transmute::<LoadFailedCallback, Callback>(load_failed),
                &state,
            )?,
            Signal::connect(
                &view,
                c"web-process-terminated",
                std::mem::transmute::<EventCallback, Callback>(web_process_terminated),
                &state,
            )?,
            Signal::connect(
                &view,
                c"create",
                std::mem::transmute::<CreateCallback, Callback>(create_web_view),
                &state,
            )?,
        ]
    };
    // Probe the renderer without depending on the official site's network response.
    let timeout = unsafe {
        (api.timeout_add)(
            STARTUP_MILLISECONDS,
            startup_timeout,
            ptr::from_ref(&state).cast_mut().cast(),
        )
    };
    ensure!(timeout != 0, "无法为 WebKitGTK 建立启动计时器");
    // The window owns a container reference after add. These calls do not outlive their arguments.
    unsafe {
        (api.set_title)(window.as_ptr(), c"HotPE 官方文档".as_ptr());
        (api.set_size)(window.as_ptr(), 1000, 720);
        (api.container_add)(window.as_ptr(), view.as_ptr());
        (api.show_all)(window.as_ptr());
        (api.load_uri)(view.as_ptr(), c"about:blank".as_ptr());
    }
    if !state.closed.get() && state.startup.get() == Startup::Waiting {
        state.run();
    }
    // The source cannot outlive the state it shares with the signal callbacks.
    unsafe { (api.source_remove)(timeout) };
    if !state.closed.get() && state.startup.get() == Startup::Ready {
        on_ready()?;
        // Now that the renderer is ready, keep network errors in its normal page UI.
        unsafe {
            (api.load_uri)(view.as_ptr(), url.as_ptr());
        }
        if !state.closed.get() {
            state.run();
        }
    }
    drop(handlers);
    drop(window);
    drop(view);
    drop(context);
    if state.closed.get() {
        return Ok(());
    }
    match state.startup.get() {
        Startup::TimedOut => bail!("WebKitGTK 文档进程启动超时"),
        Startup::Waiting | Startup::Failed => bail!("WebKitGTK 文档进程启动失败"),
        Startup::Ready => Ok(()),
    }
}
