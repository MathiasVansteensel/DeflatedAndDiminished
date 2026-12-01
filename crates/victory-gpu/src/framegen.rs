//! AMD FidelityFX frame generation for the frames the host upscales
//! (`VICTORY_FIDELITYFX_FRAMEGEN=1` beside `VICTORY_FIDELITYFX_DIR`). The
//! title asks for none: each host upscale's depth, motion vectors and
//! constants are kept ([`record`]), and those of the last submitted list feed
//! the next present, whose swap chain is AMD's proxy
//! (`amd_fidelityfx_framegeneration_dx12.dll`, the SDK's built-in 3.x
//! provider). It inserts the generated frames.
//!
//! A separate interface plane is composed over every frame instead of
//! interpolated ([`Presentation::ui_plane`]).
//!
//! shortcut: an RGBA8 swap chain only.

use std::ffi::{CStr, c_void};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_RESOURCE_BARRIER, D3D12_RESOURCE_STATES, ID3D12CommandQueue, ID3D12Device,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_R8G8B8A8_TYPELESS, DXGI_FORMAT_R8G8B8A8_UNORM,
    DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_SWAP_CHAIN_DESC1, IDXGIFactory2, IDXGISwapChain3, IDXGISwapChain4,
};
use windows::core::Interface;

use crate::host::HostList;
use crate::resource::HostTexture;

const DLL: &str = "amd_fidelityfx_framegeneration_dx12.dll";
const OK: u32 = 0;

// FidelityFX SDK v2.4.0: ffx_api.h, ffx_framegeneration.h, ffx_api_dx12.h
// and dx12/ffx_api_framegeneration_dx12.h.
const BACKEND_DX12: u64 = 2;
const GET_VERSIONS: u64 = 4;
const OVERRIDE_VERSION: u64 = 5;
const PROVIDER_VERSION: u64 = 6;
const CREATE: u64 = 0x20001;
const CONFIGURE: u64 = 0x20002;
const PREPARE: u64 = 0x2000c;
const VERSION: u64 = 0x2000e;
const SWAPCHAIN_CREATE: u64 = 0x30006;
const SWAPCHAIN_WAIT: u64 = 0x30007;
const SWAPCHAIN_VERSION: u64 = 0x3000b;
const SWAPCHAIN_UI: u64 = 0x30002;
const TEXTURE_2D: u32 = 2;
const RGBA8_UNORM: u32 = 10;
const UI_PREMULTIPLIED: u32 = 1 << 0;
// The title redraws the plane while the proxy still composes it over generated frames.
const UI_DOUBLE_BUFFERED: u32 = 1 << 1;
/// Display-resolution motion vectors, jitter cancellation, inverted and
/// infinite depth: the upscale's creation flags that also mean something here.
const MOTION_DEPTH_FLAGS: u32 = 0b11110;
const FFX_COMPUTE_READ: u32 = 1 << 2;
const FFX_PIXEL_READ: u32 = 1 << 3;
const HOST_NON_PIXEL_SHADER_RESOURCE: u32 = 0x40;

#[repr(C)]
struct Header {
    kind: u64,
    next: *mut Header,
}

fn header(kind: u64) -> Header {
    Header {
        kind,
        next: null_mut(),
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Resource {
    resource: *mut c_void,
    description: [u32; 8],
    state: u32,
}

#[repr(C)]
struct BackendDx12 {
    header: Header,
    device: *mut c_void,
}

#[repr(C)]
struct Version {
    header: Header,
    version: u32,
}

#[repr(C)]
struct Versions {
    header: Header,
    effect: u64,
    device: *mut c_void,
    count: *mut u64,
    ids: *mut u64,
    names: *mut *const std::ffi::c_char,
}

#[repr(C)]
struct ProviderOverride {
    header: Header,
    id: u64,
}

#[repr(C)]
struct SwapchainDesc {
    header: Header,
    output: *mut *mut c_void,
    hwnd: HWND,
    desc: *const DXGI_SWAP_CHAIN_DESC1,
    fullscreen_desc: *const c_void,
    factory: *mut c_void,
    queue: *mut c_void,
}

#[repr(C)]
struct Create {
    header: Header,
    flags: u32,
    display: [u32; 2],
    max_render: [u32; 2],
    format: u32,
}

type Callback = unsafe extern "C" fn(*mut Generate, *mut c_void) -> u32;

#[repr(C)]
struct Configure {
    header: Header,
    swapchain: *mut c_void,
    present_callback: *const c_void,
    present_user: *mut c_void,
    generate_callback: Option<Callback>,
    generate_user: *mut c_void,
    enabled: bool,
    allow_async: bool,
    hudless: Resource,
    flags: u32,
    only_generated: bool,
    rect: [i32; 4],
    id: u64,
}

#[repr(C)]
struct Prepare {
    header: Header,
    id: u64,
    flags: u32,
    list: *mut c_void,
    render: [u32; 2],
    jitter: [f32; 2],
    scale: [f32; 2],
    time_ms: f32,
    reset: bool,
    camera: [f32; 4],
    depth: Resource,
    motion: Resource,
    camera_position: [f32; 3],
    camera_up: [f32; 3],
    camera_right: [f32; 3],
    camera_forward: [f32; 3],
}

#[repr(C)]
struct Generate {
    header: Header,
    list: *mut c_void,
    color: Resource,
    output: [Resource; 4],
    count: u32,
}

#[repr(C)]
struct RegisterUi {
    header: Header,
    resource: Resource,
    flags: u32,
}

#[repr(C)]
struct ProviderVersion {
    header: Header,
    id: u64,
    name: *const std::ffi::c_char,
}

const _: () = {
    use std::mem::offset_of;

    // x64 offsets, so a reordered field fails even at the same size.
    assert!(size_of::<Resource>() == 48);
    assert!(offset_of!(Resource, state) == 40);
    assert!(size_of::<Versions>() == 56);
    assert!(offset_of!(Versions, names) == 48);
    assert!(size_of::<ProviderOverride>() == 24);
    assert!(size_of::<SwapchainDesc>() == 64);
    assert!(offset_of!(SwapchainDesc, queue) == 56);
    assert!(size_of::<Create>() == 40);
    assert!(offset_of!(Create, max_render) == 28);
    assert!(size_of::<Configure>() == 144);
    assert!(offset_of!(Configure, enabled) == 56);
    assert!(offset_of!(Configure, id) == 136);
    assert!(size_of::<Prepare>() == 232);
    assert!(offset_of!(Prepare, depth) == 88);
    assert!(offset_of!(Prepare, motion) == 136);
    assert!(offset_of!(Generate, color) == 24);
    assert!(offset_of!(Generate, count) == 264);
    assert!(offset_of!(RegisterUi, flags) == 64);
};

type CreateFn = unsafe extern "C" fn(*mut *mut c_void, *mut Header, *const c_void) -> u32;
type DestroyFn = unsafe extern "C" fn(*mut *mut c_void, *const c_void) -> u32;
type CallFn = unsafe extern "C" fn(*mut *mut c_void, *mut Header) -> u32;

struct Api {
    create: CreateFn,
    destroy: DestroyFn,
    configure: CallFn,
    query: CallFn,
    dispatch: CallFn,
    generator: u64,
    swapchain: u64,
}

static API: OnceLock<Api> = OnceLock::new();

/// The id of a provider of `effect` whose version is `version` (a prefix
/// when it ends in a dot). A null device lists the SDK's built-in providers.
fn find_provider(query: CallFn, effect: u64, device: *mut c_void, version: &[u8]) -> Option<u64> {
    let mut count = 0;
    let mut versions = Versions {
        header: header(GET_VERSIONS),
        effect,
        device,
        count: &mut count,
        ids: null_mut(),
        names: null_mut(),
    };
    // SAFETY: a null context asks for the versions; the description and its
    // count live through both calls.
    if unsafe { query(null_mut(), &mut versions.header) } != OK || !(1..=64).contains(&count) {
        return None;
    }
    let mut ids = vec![0; count as usize];
    let mut names = vec![null(); count as usize];
    versions.ids = ids.as_mut_ptr();
    versions.names = names.as_mut_ptr();
    // SAFETY: both arrays hold `count` entries.
    if unsafe { query(null_mut(), &mut versions.header) } != OK {
        return None;
    }
    ids.into_iter().zip(names).find_map(|(id, name)| {
        if id == 0 || name.is_null() {
            return None;
        }
        // SAFETY: the API's version names are static and NUL-terminated.
        let name = unsafe { CStr::from_ptr(name) }.to_bytes();
        let matches = if version.ends_with(b".") {
            name.starts_with(version)
        } else {
            name == version
        };
        matches.then_some(id)
    })
}

/// Loads AMD's frame generation from `dir`, which turns it on: the DLL's
/// path, or why not.
pub(crate) fn load(dir: &Path) -> Result<String, String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
        LoadLibraryExW,
    };
    // The search flags below want a full path.
    let path = std::path::absolute(dir.join(DLL)).map_err(|e| e.to_string())?;
    if !path.is_file() {
        return Err(format!("no {DLL} there"));
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let search = LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32;
    // SAFETY: a NUL-terminated path; its own folder and System32 only.
    let module = unsafe { LoadLibraryExW(wide.as_ptr(), null_mut(), search) };
    if module.is_null() {
        return Err(format!(
            "{DLL} did not load ({})",
            std::io::Error::last_os_error()
        ));
    }
    let find = |name: &CStr| {
        // SAFETY: a loaded module and a NUL-terminated name.
        unsafe { GetProcAddress(module, name.as_ptr().cast()) }
            .map(|f| f as *const c_void)
            .ok_or_else(|| format!("{DLL} has no {}", name.to_string_lossy()))
    };
    // SAFETY: the API's exports, with their signatures.
    let api = unsafe {
        let query = std::mem::transmute::<*const c_void, CallFn>(find(c"ffxQuery")?);
        Api {
            create: std::mem::transmute::<*const c_void, CreateFn>(find(c"ffxCreateContext")?),
            destroy: std::mem::transmute::<*const c_void, DestroyFn>(find(c"ffxDestroyContext")?),
            configure: std::mem::transmute::<*const c_void, CallFn>(find(c"ffxConfigure")?),
            dispatch: std::mem::transmute::<*const c_void, CallFn>(find(c"ffxDispatch")?),
            generator: find_provider(query, CREATE, null_mut(), b"3.")
                .ok_or("no built-in Frame Generation 3 provider")?,
            swapchain: find_provider(query, SWAPCHAIN_CREATE, null_mut(), b"3.")
                .ok_or("no built-in Frame Generation 3 swap chain provider")?,
            query,
        }
    };
    let _ = API.set(api);
    Ok(path.display().to_string())
}

pub(crate) fn enabled() -> bool {
    API.get().is_some() && !proxy_failed()
}

static ARMED: AtomicBool = AtomicBool::new(false);
static PROXY_FAILED: AtomicBool = AtomicBool::new(false);

pub(crate) fn proxy_failed() -> bool {
    PROXY_FAILED.load(Ordering::Acquire)
}

pub(crate) fn hud_tag() -> &'static str {
    match (enabled(), ARMED.load(Ordering::Relaxed)) {
        (false, _) => "FG:OFF",
        (true, false) => "FG:IDLE",
        (true, true) => "FG:ON",
    }
}

/// An upscaled frame's depth and motion host copies, held until the
/// present that reads them has run, and its constants.
#[derive(Clone)]
pub(crate) struct Inputs {
    pub(crate) depth: Arc<HostTexture>,
    pub(crate) motion: Arc<HostTexture>,
    pub(crate) frame: crate::external::FrameInputs,
}

// SAFETY: D3D12 resources are free-threaded; the rest is plain data.
unsafe impl Send for Inputs {}
// SAFETY: as above.
unsafe impl Sync for Inputs {}

static SUBMITTED: Mutex<Option<Inputs>> = Mutex::new(None);

/// At an upscale recorded into `list`: once the list is submitted, its
/// inputs feed the next present, which runs after it on the queue.
pub(crate) fn record(list: &HostList, inputs: Inputs) {
    list.defer_host(move || {
        *SUBMITTED.lock().unwrap_or_else(|e| e.into_inner()) = Some(inputs.clone());
    });
}

fn take_inputs() -> Option<Inputs> {
    SUBMITTED.lock().unwrap_or_else(|e| e.into_inner()).take()
}

struct Context {
    api: &'static Api,
    handle: *mut c_void,
}

// SAFETY: the presenter's mutex serializes every use, including the
// callbacks the proxy makes during Present.
unsafe impl Send for Context {}

impl Context {
    fn create(api: &'static Api, desc: &mut Header) -> Result<Self, u32> {
        let mut ctx = Self {
            api,
            handle: null_mut(),
        };
        // SAFETY: the typed chain and the handle slot live through the call.
        let code = unsafe { (api.create)(&mut ctx.handle, desc, null()) };
        if code == OK && !ctx.handle.is_null() {
            Ok(ctx)
        } else {
            Err(code)
        }
    }

    fn configure(&self, desc: &mut Configure) -> u32 {
        self.configure_raw(&mut desc.header)
    }

    fn configure_raw(&self, desc: &mut Header) -> u32 {
        // SAFETY: our context and a matching description.
        unsafe { (self.api.configure)(&mut { self.handle }, desc) }
    }

    fn dispatch(&self, desc: &mut Header) -> u32 {
        // SAFETY: our context and a matching description.
        unsafe { (self.api.dispatch)(&mut { self.handle }, desc) }
    }

    fn provider(&self) -> String {
        let mut q = ProviderVersion {
            header: header(PROVIDER_VERSION),
            id: 0,
            name: null(),
        };
        // SAFETY: a provider query on our context.
        let code = unsafe { (self.api.query)(&mut { self.handle }, &mut q.header) };
        if code != OK || q.name.is_null() {
            return String::new();
        }
        // SAFETY: a NUL-terminated name the DLL keeps.
        unsafe { CStr::from_ptr(q.name) }
            .to_string_lossy()
            .into_owned()
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        // SAFETY: owned, and no present that names it is in the air.
        unsafe { (self.api.destroy)(&mut self.handle, null()) };
    }
}

struct Generator {
    context: Context,
    generated: AtomicU64,
    error: AtomicU32,
}

impl Generator {
    fn fail(&self, code: u32) {
        let _ = self
            .error
            .compare_exchange(OK, code, Ordering::AcqRel, Ordering::Acquire);
    }
}

unsafe extern "C" fn generate(desc: *mut Generate, user: *mut c_void) -> u32 {
    // SAFETY: `user` is the boxed generator we configured; `desc` is the
    // SDK's live description.
    let g = unsafe { &*user.cast::<Generator>() };
    let failed = g.error.load(Ordering::Acquire);
    if failed != OK {
        return failed;
    }
    // SAFETY: as above.
    let code = unsafe { (g.context.api.dispatch)(&mut { g.context.handle }, desc.cast()) };
    if code == OK {
        // SAFETY: as above; the SDK may have updated the count.
        let count = unsafe { std::ptr::addr_of!((*desc).count).read() };
        g.generated.fetch_add(u64::from(count), Ordering::Relaxed);
    } else {
        g.fail(code);
    }
    code
}

/// Frame generation for one presenter: the proxy swap chain's context and
/// the generator for the current sizes.
pub(crate) struct Presentation {
    api: &'static Api,
    proxy: Context,
    generator: Option<Box<Generator>>,
    key: Option<([u32; 2], [u32; 2], u32)>,
    armed: bool,
    next_id: u64,
    continuous: u64,
    last_frame: u64,
    base_presents: u32,
    logged: bool,
    held: Option<Inputs>,
    ui_registered: bool,
    ui_texture: Option<ID3D12Resource>,
    retry_after: Option<Instant>,
}

impl Presentation {
    /// The proxy swap chain for `hwnd`, in place of a plain one; `None` when
    /// off, for another format, or if the SDK refuses it.
    pub(crate) fn create(
        factory: &IDXGIFactory2,
        queue: &ID3D12CommandQueue,
        hwnd: HWND,
        desc: &DXGI_SWAP_CHAIN_DESC1,
    ) -> Option<(IDXGISwapChain3, Self)> {
        if proxy_failed() {
            return None;
        }
        let api = API.get()?;
        if desc.Format != DXGI_FORMAT_R8G8B8A8_UNORM {
            tracing::warn!(
                format = desc.Format.0,
                "FidelityFX frame generation: only an RGBA8 swap chain; presenting without it"
            );
            return None;
        }
        let mut version = Version {
            header: header(SWAPCHAIN_VERSION),
            version: 4 << 22,
        };
        let mut provider = ProviderOverride {
            header: Header {
                kind: OVERRIDE_VERSION,
                next: &mut version.header,
            },
            id: api.swapchain,
        };
        let mut output = null_mut();
        let mut args = SwapchainDesc {
            header: Header {
                kind: SWAPCHAIN_CREATE,
                next: &mut provider.header,
            },
            output: &mut output,
            hwnd,
            desc,
            fullscreen_desc: null(),
            factory: factory.as_raw(),
            queue: queue.as_raw(),
        };
        let proxy = Context::create(api, &mut args.header)
            .inspect_err(|code| {
                tracing::warn!(
                    code,
                    "FidelityFX frame generation: no proxy swap chain; presenting without it"
                )
            })
            .ok()?;
        if output.is_null() {
            return None;
        }
        // SAFETY: the SDK returned an owned IDXGISwapChain4 reference.
        let swap_chain = unsafe { IDXGISwapChain4::from_raw(output) }.cast().ok()?;
        tracing::info!(
            provider = proxy.provider(),
            "FidelityFX frame generation: proxy swap chain"
        );
        Some((
            swap_chain,
            Self {
                api,
                proxy,
                generator: None,
                key: None,
                armed: false,
                next_id: 0,
                continuous: 0,
                last_frame: 0,
                base_presents: 0,
                logged: false,
                held: None,
                ui_registered: false,
                ui_texture: None,
                retry_after: None,
            },
        ))
    }

    /// The interface the proxy composes over the coming presents, or none.
    pub(crate) fn set_ui(&mut self, ui: Option<&UiPlane>) {
        if ui.is_none() && !self.ui_registered {
            return;
        }
        let mut desc = RegisterUi {
            header: header(SWAPCHAIN_UI),
            resource: ui.map_or(
                Resource {
                    resource: null_mut(),
                    description: [0; 8],
                    state: 0,
                },
                |u| u.resource,
            ),
            flags: UI_PREMULTIPLIED | UI_DOUBLE_BUFFERED,
        };
        let code = self.proxy.configure_raw(&mut desc.header);
        if code != OK {
            tracing::warn!(
                code,
                "FidelityFX frame generation: interface plane not registered"
            );
            return;
        }
        if ui.is_some() && !self.ui_registered {
            tracing::info!(
                "FidelityFX frame generation: the interface plane is composed over every frame"
            );
        }
        self.ui_registered = ui.is_some();
    }

    /// Off for the coming presents: waits for the proxy's queued frames.
    pub(crate) fn disable(&mut self, chain: &IDXGISwapChain3) {
        if !self.armed {
            return;
        }
        if let Some(g) = &self.generator {
            let code = g.context.configure(&mut self.config(chain, false, [0; 2]));
            if code != OK {
                PROXY_FAILED.store(true, Ordering::Release);
                tracing::warn!(
                    code,
                    "FidelityFX frame generation: replacing the proxy after disable failed"
                );
            }
        }
        let code = self.proxy.dispatch(&mut header(SWAPCHAIN_WAIT));
        if code != OK {
            PROXY_FAILED.store(true, Ordering::Release);
            tracing::warn!(
                code,
                "FidelityFX frame generation: replacing the proxy after wait failed"
            );
        }
        self.armed = false;
        ARMED.store(false, Ordering::Relaxed);
    }

    fn config(&self, chain: &IDXGISwapChain3, armed: bool, display: [u32; 2]) -> Configure {
        let generator = self.generator.as_deref().filter(|_| armed);
        Configure {
            header: header(CONFIGURE),
            swapchain: chain.as_raw(),
            present_callback: null(),
            present_user: null_mut(),
            generate_callback: generator.map(|_| generate as Callback),
            generate_user: generator
                .map_or(null_mut(), |g| std::ptr::from_ref(g).cast_mut().cast()),
            enabled: armed,
            allow_async: false,
            hudless: Resource {
                resource: null_mut(),
                description: [0; 8],
                state: 0,
            },
            flags: 0,
            only_generated: false,
            rect: [0, 0, display[0] as i32, display[1] as i32],
            id: self.next_id,
        }
    }

    /// Before presenting `frame` at `display` size: the generator gets the
    /// last submitted upscale's depth and motion, recorded into `list`,
    /// which runs before the present. True if this present generates frames.
    pub(crate) fn prepare(
        &mut self,
        chain: &IDXGISwapChain3,
        device: &ID3D12Device,
        list: &HostList,
        display: [u32; 2],
        frame: u64,
    ) -> bool {
        let Some(input) = take_inputs().filter(|i| {
            i.frame
                .render
                .into_iter()
                .zip(display)
                .all(|(r, d)| r > 0 && r <= d)
        }) else {
            self.disable(chain);
            return false;
        };
        let key = (
            display,
            input.frame.render,
            input.frame.flags & MOTION_DEPTH_FLAGS,
        );
        if self.retry_after.is_some_and(|after| Instant::now() < after) {
            return false;
        }
        if self.key != Some(key) {
            self.renew(chain, device, key);
            if proxy_failed() {
                return false;
            }
        }
        let Some(g) = &self.generator else {
            return false;
        };
        if g.error.load(Ordering::Acquire) != OK {
            if self.retry_after.is_none() {
                self.failed(chain);
            }
            // Only a new generator (a changed key or a new presenter) may arm again.
            return false;
        }
        let reset = input.frame.reset || !self.armed || self.last_frame + 1 != frame;
        let mut barriers = Vec::new();
        let depth = read(list, &input.depth, input.frame.depth_desc, &mut barriers);
        let motion = read(list, &input.motion, input.frame.motion_desc, &mut barriers);
        if !barriers.is_empty() {
            // SAFETY: an open list and textures the inputs hold.
            unsafe { list.list.ResourceBarrier(&barriers) };
        }
        let code = g.context.configure(&mut self.config(chain, true, display));
        if code != OK {
            tracing::warn!(code, "FidelityFX frame generation: configure failed");
            g.fail(code);
            self.armed = true;
            self.failed(chain);
            return false;
        }
        let mut prepare = Prepare {
            header: header(PREPARE),
            id: self.next_id,
            flags: 0,
            list: list.list.as_raw(),
            render: input.frame.render,
            jitter: input.frame.jitter,
            scale: input.frame.motion_scale,
            time_ms: input.frame.frame_time_ms,
            reset,
            camera: input.frame.camera,
            depth,
            motion,
            camera_position: [0.0; 3],
            camera_up: [0.0, 1.0, 0.0],
            camera_right: [1.0, 0.0, 0.0],
            camera_forward: [0.0, 0.0, 1.0],
        };
        let code = g.context.dispatch(&mut prepare.header);
        self.held = Some(input);
        if code != OK {
            tracing::warn!(code, "FidelityFX frame generation: prepare failed");
            g.fail(code);
            self.armed = true;
            self.failed(chain);
            return false;
        }
        self.armed = true;
        ARMED.store(true, Ordering::Relaxed);
        self.last_frame = frame;
        self.next_id += 1;
        self.continuous += u64::from(!reset);
        if self.next_id == 1 {
            let (screen, render, _) = key;
            tracing::info!(
                frame,
                ?render,
                ?screen,
                "FidelityFX frame generation: first upscaled frame's depth and motion given to it"
            );
        }
        true
    }

    /// The inputs the last [`Presentation::prepare`] recorded, for the
    /// caller to hold until that list has run.
    pub(crate) fn take_held(&mut self) -> Option<Inputs> {
        self.held.take()
    }

    fn renew(
        &mut self,
        chain: &IDXGISwapChain3,
        device: &ID3D12Device,
        key: ([u32; 2], [u32; 2], u32),
    ) {
        self.disable(chain);
        if proxy_failed() {
            return;
        }
        if self.generator.is_some() {
            // Presents sent ahead may still run the old generator's prepare.
            crate::host::settle_for_present();
        }
        self.generator = None;
        self.key = Some(key);
        self.retry_after = None;
        self.next_id = 0;
        self.continuous = 0;
        self.logged = false;
        // SAFETY: a live proxy swap chain; the presenter serializes us.
        self.base_presents = unsafe { chain.GetLastPresentCount() }.unwrap_or(0);
        let (screen, render, flags) = key;
        let mut backend = BackendDx12 {
            header: header(BACKEND_DX12),
            device: device.as_raw(),
        };
        let mut version = Version {
            header: Header {
                kind: VERSION,
                next: &mut backend.header,
            },
            version: (4 << 22) | 2,
        };
        let mut provider = ProviderOverride {
            header: Header {
                kind: OVERRIDE_VERSION,
                next: &mut version.header,
            },
            id: self.api.generator,
        };
        let mut args = Create {
            header: Header {
                kind: CREATE,
                next: &mut provider.header,
            },
            flags,
            display: screen,
            max_render: render,
            format: RGBA8_UNORM,
        };
        match Context::create(self.api, &mut args.header) {
            Ok(context) => {
                tracing::info!(
                    provider = context.provider(),
                    ?screen,
                    ?render,
                    "FidelityFX frame generation: generator for the upscaled frames"
                );
                self.generator = Some(Box::new(Generator {
                    context,
                    generated: AtomicU64::new(0),
                    error: AtomicU32::new(0),
                }));
            }
            Err(code) => {
                self.failed(chain);
                tracing::warn!(
                    code,
                    ?screen,
                    ?render,
                    "FidelityFX frame generation: no generator"
                )
            }
        }
    }

    /// After presenting `frame`: a failed generation switches it off; the
    /// first steady stretch is logged.
    pub(crate) fn presented(&mut self, chain: &IDXGISwapChain3, frame: u64) {
        let Some(g) = &self.generator else {
            return;
        };
        let error = g.error.load(Ordering::Acquire);
        if error != OK {
            tracing::warn!(error, "FidelityFX frame generation: generating failed; off");
            self.failed(chain);
        } else if !self.logged && self.continuous >= 2 && g.generated.load(Ordering::Relaxed) >= 3 {
            // SAFETY: a live proxy swap chain.
            let presents = unsafe { chain.GetLastPresentCount() }
                .unwrap_or(0)
                .saturating_sub(self.base_presents);
            tracing::info!(
                frame,
                rendered = self.next_id,
                generated = g.generated.load(Ordering::Relaxed),
                presents,
                "FidelityFX frame generation: generated frames"
            );
            self.logged = true;
        }
    }

    pub(crate) fn present_failed(&mut self, chain: &IDXGISwapChain3, code: u32) {
        if let Some(g) = &self.generator {
            g.fail(code);
        }
        self.failed(chain);
    }

    fn failed(&mut self, chain: &IDXGISwapChain3) {
        self.retry_after = Some(Instant::now() + Duration::from_secs(2));
        self.disable(chain);
    }

    pub(crate) fn generated_count(&self) -> u64 {
        self.generator
            .as_ref()
            .map_or(0, |g| g.generated.load(Ordering::Relaxed))
    }
}

/// Timing of render-thread presents. DXGI timestamps refer to the displayed
/// present reported by the swap chain, when the platform exposes them.
#[derive(Default)]
pub(crate) struct PresentTiming {
    last: Option<Instant>,
    displayed: Option<(u32, i64)>,
    rendered: u64,
}

impl PresentTiming {
    pub(crate) fn enabled() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| crate::switch::on("VICTORY_PRESENT_TIMING"))
    }

    pub(crate) fn record(
        &mut self,
        chain: &IDXGISwapChain3,
        frame: u64,
        start: Instant,
        status: windows::core::HRESULT,
        generated: u64,
        generation_armed: bool,
    ) {
        let done = Instant::now();
        let interval_us = self
            .last
            .map(|last| done.duration_since(last).as_micros() as u64);
        if status == windows::Win32::Foundation::S_OK {
            self.last = Some(done);
            self.rendered += 1;
        } else {
            self.last = None;
        }
        let mut stats = windows::Win32::Graphics::Dxgi::DXGI_FRAME_STATISTICS::default();
        // SAFETY: a live swap chain and a writable statistics structure.
        let have_stats = unsafe { chain.GetFrameStatistics(&mut stats) }.is_ok();
        let mut displayed = None;
        let mut display_interval_qpc = None;
        if have_stats {
            let now = (stats.PresentCount, stats.SyncQPCTime);
            if self.displayed != Some(now) {
                if let Some((count, qpc)) = self.displayed
                    && now.0 > count
                    && now.1 > qpc
                {
                    displayed = Some(now.0 - count);
                    display_interval_qpc = Some(now.1 - qpc);
                }
                self.displayed = Some(now);
            }
        } else {
            self.displayed = None;
        }
        tracing::info!(
            frame,
            rendered = self.rendered,
            status = status.0,
            blocked_us = done.duration_since(start).as_micros() as u64,
            ?interval_us,
            generated,
            generation_armed,
            ?displayed,
            ?display_interval_qpc,
            "present timing"
        );
    }
}

/// An interface plane as the proxy composes it: our copy of the title's,
/// left in copy-destination state for the panel to draw over until
/// [`UiPlane::finish`].
pub(crate) struct UiPlane {
    texture: ID3D12Resource,
    resource: Resource,
}

impl UiPlane {
    pub(crate) fn texture(&self) -> &ID3D12Resource {
        &self.texture
    }

    /// Readable by the proxy from here on in `list`.
    pub(crate) fn finish(&self, list: &HostList) {
        use windows::Win32::Graphics::Direct3D12::*;
        // SAFETY: an open list; the texture lives through it.
        unsafe {
            list.list.ResourceBarrier(&[crate::host::transition(
                &self.texture,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_ALL_SHADER_RESOURCE,
            )])
        };
    }
}

impl Presentation {
    /// `plane` (in host state `state`), copied in `list` to a texture the
    /// proxy composes over the coming frames; `None` for what it cannot
    /// take, which leaves the interface to the composer.
    pub(crate) fn ui_plane(
        &mut self,
        device: &ID3D12Device,
        list: &HostList,
        plane: &ID3D12Resource,
        state: D3D12_RESOURCE_STATES,
        display: [u32; 2],
        scene: DXGI_FORMAT,
    ) -> Option<UiPlane> {
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
        let rgba8 = |f: DXGI_FORMAT| {
            matches!(
                f,
                DXGI_FORMAT_R8G8B8A8_TYPELESS
                    | DXGI_FORMAT_R8G8B8A8_UNORM
                    | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB
            )
        };
        // SAFETY: a live resource.
        let desc = unsafe { plane.GetDesc() };
        let fits =
            [desc.Width as u32, desc.Height] == display && rgba8(desc.Format) && rgba8(scene);
        if !fits {
            static ONCE: std::sync::Once = std::sync::Once::new();
            let screen = display;
            ONCE.call_once(|| {
                tracing::warn!(plane = ?[desc.Width as u32, desc.Height], plane_format = desc.Format.0,
                    ?screen, scene = scene.0,
                    "FidelityFX frame generation: the interface plane is interpolated with the scene");
            });
            return None;
        }
        let fresh = self.ui_texture.as_ref().is_none_or(|t| {
            // SAFETY: a live resource.
            let have = unsafe { t.GetDesc() };
            (have.Width, have.Height) != (desc.Width, desc.Height)
        });
        if fresh {
            let own = D3D12_RESOURCE_DESC {
                Alignment: 0,
                MipLevels: 1,
                DepthOrArraySize: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                ..desc
            };
            let mut texture: Option<ID3D12Resource> = None;
            // SAFETY: plain resource creation on our device.
            let made = unsafe {
                device.CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_DEFAULT,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    &own,
                    D3D12_RESOURCE_STATE_ALL_SHADER_RESOURCE,
                    None,
                    &mut texture,
                )
            };
            if let Err(e) = made {
                tracing::warn!(error = %e, "FidelityFX frame generation: no texture for the interface plane");
                return None;
            }
            self.ui_texture = texture;
        }
        let own = self.ui_texture.clone()?;
        list.keep(&own);
        let mut before = vec![crate::host::transition(
            &own,
            D3D12_RESOURCE_STATE_ALL_SHADER_RESOURCE,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )];
        let mut after = Vec::new();
        if state != D3D12_RESOURCE_STATE_COPY_SOURCE {
            before.push(crate::host::transition(
                plane,
                state,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            ));
            after.push(crate::host::transition(
                plane,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                state,
            ));
        }
        // SAFETY: an open list; both textures live through it.
        unsafe {
            list.list.ResourceBarrier(&before);
            list.list.CopyResource(&own, plane);
            if !after.is_empty() {
                list.list.ResourceBarrier(&after);
            }
        }
        let resource = Resource {
            resource: own.as_raw(),
            description: [TEXTURE_2D, RGBA8_UNORM, display[0], display[1], 1, 1, 0, 0],
            state: FFX_COMPUTE_READ | FFX_PIXEL_READ,
        };
        Some(UiPlane {
            texture: own,
            resource,
        })
    }
}

fn read(
    list: &HostList,
    copy: &Arc<HostTexture>,
    description: [u32; 8],
    barriers: &mut Vec<D3D12_RESOURCE_BARRIER>,
) -> Resource {
    let wanted = HOST_NON_PIXEL_SHADER_RESOURCE;
    if let Some(before) = list.move_copy(copy.clone(), wanted) {
        barriers.push(crate::host::transition(
            &copy.texture,
            D3D12_RESOURCE_STATES(before as i32),
            D3D12_RESOURCE_STATES(wanted as i32),
        ));
    }
    Resource {
        resource: copy.texture.as_raw(),
        description,
        state: FFX_COMPUTE_READ,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callback_failure_stays_latched_until_the_generator_is_recreated() {
        unsafe extern "C" fn create(_: *mut *mut c_void, _: *mut Header, _: *const c_void) -> u32 {
            OK
        }
        unsafe extern "C" fn destroy(_: *mut *mut c_void, _: *const c_void) -> u32 {
            OK
        }
        unsafe extern "C" fn dispatch(_: *mut *mut c_void, desc: *mut Header) -> u32 {
            // SAFETY: this test calls generate with a live Generate.
            if unsafe { (*desc.cast::<Generate>()).count } == 0 {
                19
            } else {
                OK
            }
        }
        static SDK: Api = Api {
            create,
            destroy,
            configure: dispatch,
            query: dispatch,
            dispatch,
            generator: 0,
            swapchain: 0,
        };
        let make = || Generator {
            context: Context {
                api: &SDK,
                handle: null_mut(),
            },
            generated: AtomicU64::new(0),
            error: AtomicU32::new(OK),
        };
        let empty = Resource {
            resource: null_mut(),
            description: [0; 8],
            state: 0,
        };
        let mut desc = Generate {
            header: header(0),
            list: null_mut(),
            color: empty,
            output: [empty; 4],
            count: 0,
        };
        let mut first = make();
        let mut replacement = make();
        let call = |g: &mut Generator, d: &mut Generate| unsafe {
            generate(d, std::ptr::from_mut(g).cast())
        };
        assert_eq!(call(&mut first, &mut desc), 19);
        desc.count = 1;
        assert_eq!(call(&mut first, &mut desc), 19);
        assert_eq!(first.generated.load(Ordering::Relaxed), 0);
        assert_eq!(call(&mut replacement, &mut desc), OK);
        assert_eq!(replacement.generated.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn without_the_dll_frame_generation_stays_off() {
        let dir = std::env::temp_dir().join("victory-no-framegen");
        let _ = std::fs::create_dir_all(&dir);
        assert!(load(&dir).unwrap_err().contains(DLL));
    }

    #[test]
    fn selects_the_builtin_three_provider_for_each_effect() {
        unsafe extern "C" fn query(ctx: *mut *mut c_void, desc: *mut Header) -> u32 {
            // SAFETY: find_provider passes its live Versions description.
            let versions = unsafe { &mut *desc.cast::<Versions>() };
            if !ctx.is_null() || versions.header.kind != GET_VERSIONS || !versions.device.is_null()
            {
                return 1;
            }
            let provider_id = match versions.effect {
                CREATE => 31,
                SWAPCHAIN_CREATE => 32,
                _ => return 1,
            };
            // SAFETY: the count is live; on the second call both arrays hold two.
            unsafe {
                if versions.ids.is_null() {
                    *versions.count = 2;
                } else {
                    *versions.ids = 40;
                    *versions.ids.add(1) = provider_id;
                    *versions.names = c"4.0.2".as_ptr();
                    *versions.names.add(1) = c"3.1.6".as_ptr();
                }
            }
            OK
        }

        assert_eq!(find_provider(query, CREATE, null_mut(), b"3."), Some(31));
        assert_eq!(
            find_provider(query, SWAPCHAIN_CREATE, null_mut(), b"3."),
            Some(32)
        );
    }
}
