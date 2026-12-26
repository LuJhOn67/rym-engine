//! The screen behind the window, for the glass to bend (Windows only).
//!
//! WHY. Windows gives a program no pixels of what lies behind its window, so the glass could only
//! frost it (Acrylic). To bend it, the engine looks at the screen itself, without its own window.
//!
//! HOW. DXGI Desktop Duplication on a Direct3D 11 device on the SAME adapter as wgpu's Direct3D 12
//! device. Every new desktop picture is copied, on the GPU, into one of `RING` textures that are
//! shared by NT handle; wgpu opens the same textures (see `import`), so no pixel goes through the
//! CPU. Our own window is left out of the picture by `WDA_EXCLUDEFROMCAPTURE` (done by the
//! caller): otherwise the glass would bend its own picture. That flag hides the window from
//! screenshots, OBS and screen sharing too, which is why the whole thing is an opt-in setting.
//!
//! NO WAITING. The capture runs on its own thread. The drawing never waits for it: it reads the
//! index of the newest finished picture (`published`). A picture is published only after the GPU
//! has finished copying it (an event query), and the writer goes round `RING` textures, so a
//! texture is not written again until three newer pictures exist; the drawing reads the newest
//! one within a frame or two.
//!
//! IDLE. A picture is copied whenever the desktop changes (so the mirror is always whole), but the
//! window is woken only when a changed part touches the window (plus a margin for the bend), so a
//! static desktop, or a change elsewhere, costs no drawing.

#![allow(unsafe_op_in_unsafe_fn)] // the whole file is Windows COM calls, each one unsafe

use std::ffi::c_void;
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HANDLE, HMODULE, HWND, LPARAM, LRESULT, LUID, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmFlush, DwmGetWindowAttribute};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{GetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WM_SYSCOMMAND};
use windows::Win32::UI::WindowsAndMessaging::{GW_HWNDPREV, GWL_EXSTYLE, GetWindow, GetWindowLongPtrW, GetWindowRect, IsIconic, IsWindowVisible, WS_EX_LAYERED, WS_EX_TRANSPARENT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_QUERY_DESC, D3D11_QUERY_EVENT,
    D3D11_RESOURCE_MISC_SHARED, D3D11_RESOURCE_MISC_SHARED_NTHANDLE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11CreateDevice,
    ID3D11Device, ID3D11DeviceContext, ID3D11Query, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, DXGI_SHARED_RESOURCE_READ, IDXGIAdapter1, IDXGIFactory4,
    IDXGIOutput1, IDXGIOutput5, IDXGIOutputDuplication, IDXGIResource, IDXGIResource1,
};
use windows::core::Interface;

/// Textures in the ring: the one being drawn from, the newest, and the ones being written.
pub const RING: usize = 4;

/// The window's box in the captured monitor's pixels, and a margin around it that counts as "touching".
const MARGIN: i32 = 96;

/// What the capture thread tells the drawing when it has started.
struct Started {
    /// NT handles of the ring textures, as numbers (a handle is only a number inside this process).
    handles: [usize; RING],
    /// The monitor's size and place on the desktop, in pixels.
    size: [u32; 2],
    origin: [i32; 2],
}

// A message nobody takes (the start timed out) still owns its handles.
impl Drop for Started {
    fn drop(&mut self) {
        close(&self.handles);
    }
}

/// An open NT handle keeps its texture alive: without this each start leaks the whole ring.
fn close(handles: &[usize; RING]) {
    for &h in handles.iter().filter(|&&h| h != 0) {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(HANDLE(h as *mut c_void));
        }
    }
}

pub struct Capture {
    stop: Arc<AtomicBool>,
    published: Arc<AtomicUsize>,
    /// Pictures published so far (for measuring).
    total: Arc<AtomicUsize>,
    /// Where the window is, in this monitor's pixels: x, y, width, height.
    window: Arc<[AtomicI32; 4]>,
    /// The window itself: what is above it is left out of the picture.
    id: Arc<AtomicIsize>,
    /// Set when the captured monitor handle stays invalid (unplugged / resolution changed).
    restart: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
    handles: [usize; RING],
    pub size: [u32; 2],
    pub origin: [i32; 2],
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
        close(&self.handles);
    }
}

/// A capture on its way: [`Starting::poll`] it until it answers.
pub struct Starting {
    rx: Receiver<Result<Started, String>>,
    /// The capture to be; None once it has been handed over.
    cap: Option<Capture>,
    deadline: Instant,
}

impl Starting {
    /// Runs `work` on the capture thread and returns at once. `work` gets the sender for its
    /// answer, the flags and counters it shares with the [`Capture`], and calls `wake` itself.
    fn launch(work: impl FnOnce(Sender<Result<Started, String>>, Shared) + Send + 'static) -> Result<Starting, String> {
        let shared = Shared::default();
        let theirs = shared.clone();
        let (tx, rx) = channel();
        let join = std::thread::Builder::new().name("rym-capture".into()).spawn(move || work(tx, theirs)).map_err(|e| e.to_string())?;
        let Shared { stop, published, total, window, id, restart } = shared;
        let cap = Capture { stop, published, total, window, id, restart, join: Some(join), handles: [0; RING], size: [0; 2], origin: [0; 2] };
        Ok(Starting { rx, cap: Some(cap), deadline: Instant::now() + Duration::from_secs(5) })
    }

    /// None while it is still starting. Answers once; drop it after that.
    pub fn poll(&mut self) -> Option<Result<Capture, String>> {
        match self.rx.try_recv() {
            // The handles move to the Capture; zeros are left behind for Started's drop.
            Ok(Ok(mut started)) => self.cap.take().map(|mut c| {
                c.handles = std::mem::take(&mut started.handles);
                (c.size, c.origin) = (started.size, started.origin);
                Ok(c)
            }),
            Ok(Err(e)) => Some(Err(e)),
            Err(TryRecvError::Disconnected) => Some(Err("the capture thread stopped".into())),
            Err(TryRecvError::Empty) if Instant::now() >= self.deadline => Some(Err("capture did not start in 5 s".into())),
            Err(TryRecvError::Empty) => None,
        }
    }

    /// When [`Starting::poll`] gives up: the window wakes then, in case nothing else did.
    pub fn deadline(&self) -> Instant {
        self.deadline
    }
}

// Given up (switched off, or too slow): told to stop, never waited for.
impl Drop for Starting {
    fn drop(&mut self) {
        if let Some(c) = &mut self.cap {
            c.stop.store(true, Ordering::Relaxed);
            c.join.take();
        }
    }
}

/// What the capture thread and the drawing both hold.
#[derive(Clone, Default)]
struct Shared {
    stop: Arc<AtomicBool>,
    published: Arc<AtomicUsize>,
    total: Arc<AtomicUsize>,
    window: Arc<[AtomicI32; 4]>,
    id: Arc<AtomicIsize>,
    restart: Arc<AtomicBool>,
}

impl Capture {
    /// Starts looking at the monitor that has the point `at` (desktop pixels), on the adapter with
    /// this `luid`, without waiting for it. `wake` is called (from the capture thread) once it has
    /// started or failed, and then when the window should be drawn again.
    pub fn start(luid: (u32, i32), at: (i32, i32), wake: impl Fn() + Send + 'static) -> Result<Starting, String> {
        Starting::launch(move |tx, s| unsafe {
            match Worker::new(luid, at) {
                Ok(mut worker) => {
                    let _ = tx.send(Ok(Started { handles: worker.handles, size: worker.size, origin: worker.origin }));
                    wake();
                    worker.run(&s, &wake);
                }
                Err(e) => {
                    let _ = tx.send(Err(e));
                    wake();
                }
            }
        })
    }

    /// The window and its box in desktop pixels (the capture turns it into the monitor's own).
    pub fn set_window(&self, hwnd: isize, x: i32, y: i32, w: i32, h: i32) {
        self.id.store(hwnd, Ordering::Relaxed);
        let o = self.origin;
        for (slot, v) in self.window.iter().zip([x - o[0], y - o[1], w, h]) {
            slot.store(v, Ordering::Relaxed);
        }
    }

    /// True if the monitor handle became stale (resolution change or disconnect) and should be reopened.
    pub fn needs_restart(&self) -> bool {
        self.restart.load(Ordering::Relaxed)
    }

    /// How many pictures have been published since the start.
    pub fn total(&self) -> usize {
        self.total.load(Ordering::Relaxed)
    }

    /// The ring texture with the newest finished picture.
    pub fn published(&self) -> usize {
        self.published.load(Ordering::Acquire)
    }

    /// Opens the ring textures on wgpu's Direct3D 12 device, so the shader reads them directly.
    pub fn import(&self, device: &wgpu::Device) -> Result<Vec<wgpu::Texture>, String> {
        unsafe {
            let hal = device.as_hal::<wgpu::hal::api::Dx12>().ok_or("the graphics device is not Direct3D 12")?;
            let d3d12 = hal.raw_device().clone();
            drop(hal);
            let size = wgpu::Extent3d { width: self.size[0], height: self.size[1], depth_or_array_layers: 1 };
            let desc = wgpu::TextureDescriptor {
                label: Some("desktop"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Bgra8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            };
            let mut out = Vec::new();
            for h in self.handles {
                let mut resource: Option<windows::Win32::Graphics::Direct3D12::ID3D12Resource> = None;
                d3d12.OpenSharedHandle(HANDLE(h as *mut c_void), &mut resource).map_err(|e| format!("OpenSharedHandle: {e}"))?;
                let resource = resource.ok_or("no resource")?;
                let raw = wgpu::hal::dx12::Device::texture_from_raw(resource, wgpu::TextureFormat::Bgra8Unorm, wgpu::TextureDimension::D2, size, 1, 1);
                out.push(device.create_texture_from_hal::<wgpu::hal::api::Dx12>(raw, &desc, wgpu::wgt::TextureUses::UNINITIALIZED));
            }
            Ok(out)
        }
    }
}

/// The adapter's id, to find the same graphics card on the Direct3D 11 side.
pub fn adapter_luid(device: &wgpu::Device) -> Option<(u32, i32)> {
    unsafe {
        let hal = device.as_hal::<wgpu::hal::api::Dx12>()?;
        let l = hal.raw_device().GetAdapterLuid();
        Some((l.LowPart, l.HighPart))
    }
}

/// Sleeps `time`, or until the capture is told to stop: dropping it waits for this thread.
fn nap(stop: &AtomicBool, time: Duration) {
    let end = Instant::now() + time;
    while !stop.load(Ordering::Relaxed) {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        std::thread::sleep(left.min(Duration::from_millis(50)));
    }
}

struct Worker {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    output: IDXGIOutput1,
    dupl: IDXGIOutputDuplication,
    ring: Vec<ID3D11Texture2D>,
    query: ID3D11Query,
    handles: [usize; RING],
    size: [u32; 2],
    origin: [i32; 2],
}

unsafe fn rect_contains(r: &RECT, p: (i32, i32)) -> bool {
    p.0 >= r.left && p.0 < r.right && p.1 >= r.top && p.1 < r.bottom
}

impl Worker {
    unsafe fn new(luid: (u32, i32), at: (i32, i32)) -> Result<Worker, String> {
        let e = |what: &'static str| move |err: windows::core::Error| format!("{what}: {err}");
        let factory: IDXGIFactory4 = CreateDXGIFactory1().map_err(e("CreateDXGIFactory1"))?;
        let adapter: IDXGIAdapter1 = factory.EnumAdapterByLuid(LUID { LowPart: luid.0, HighPart: luid.1 }).map_err(e("EnumAdapterByLuid"))?;
        // The monitor that has the point, among the outputs of this adapter.
        let mut found: Option<(IDXGIOutput1, RECT)> = None;
        let mut i = 0;
        while let Ok(o) = adapter.EnumOutputs(i) {
            let desc = o.GetDesc().map_err(e("output desc"))?;
            if rect_contains(&desc.DesktopCoordinates, at) {
                found = Some((o.cast::<IDXGIOutput1>().map_err(e("IDXGIOutput1"))?, desc.DesktopCoordinates));
                break;
            }
            i += 1;
        }
        let (output, rc) = found.ok_or("no monitor on this graphics card")?;
        let size = [(rc.right - rc.left).max(1) as u32, (rc.bottom - rc.top).max(1) as u32];

        let mut device = None;
        let mut ctx = None;
        D3D11CreateDevice(&adapter, D3D_DRIVER_TYPE_UNKNOWN, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut ctx))
            .map_err(e("D3D11CreateDevice"))?;
        let (device, ctx) = (device.ok_or("no D3D11 device")?, ctx.ok_or("no D3D11 context")?);
        // First, because it is the one that fails while a full-screen game holds the screen, and a
        // failure after the handles below would leak the whole ring (they are only closed in Drop).
        let dupl = Self::duplicate(&output, &device)?;

        // The pictures the glass reads: one per ring place, shared by NT handle.
        let desc = D3D11_TEXTURE2D_DESC {
            Width: size[0],
            Height: size[1],
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: (D3D11_RESOURCE_MISC_SHARED.0 | D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0) as u32,
        };
        let mut ring = Vec::new();
        let mut handles = [0usize; RING];
        for slot in handles.iter_mut() {
            let mut t = None;
            device.CreateTexture2D(&desc, None, Some(&mut t)).map_err(e("CreateTexture2D"))?;
            let t = t.ok_or("no texture")?;
            let h = t.cast::<IDXGIResource1>().map_err(e("IDXGIResource1"))?.CreateSharedHandle(None, DXGI_SHARED_RESOURCE_READ.0, None).map_err(e("CreateSharedHandle"))?;
            *slot = h.0 as usize;
            ring.push(t);
        }
        let mut query = None;
        device.CreateQuery(&D3D11_QUERY_DESC { Query: D3D11_QUERY_EVENT, MiscFlags: 0 }, Some(&mut query)).map_err(e("CreateQuery"))?;
        let query = query.ok_or("no query")?;
        Ok(Worker { device, ctx, output, dupl, ring, query, handles, size, origin: [rc.left, rc.top] })
    }

    /// Asks for 8-bit pictures: on an HDR monitor Windows converts them for us.
    unsafe fn duplicate(output: &IDXGIOutput1, device: &ID3D11Device) -> Result<IDXGIOutputDuplication, String> {
        if let Ok(o5) = output.cast::<IDXGIOutput5>()
            && let Ok(d) = o5.DuplicateOutput1(device, 0, &[DXGI_FORMAT_B8G8R8A8_UNORM])
        {
            return Ok(d);
        }
        output.DuplicateOutput(device).map_err(|e| format!("DuplicateOutput: {e} (is another program already duplicating this screen?)"))
    }

    unsafe fn run(&mut self, shared: &Shared, wake: &(dyn Fn() + Send)) {
        let Shared { stop, published, total, window, id, restart } = shared;
        let mut rects = vec![RECT::default(); 64];
        let mut lost = 0u32;
        // Never gives up on its own: after a long full-screen game the screen comes back, and so does the glass.
        while !stop.load(Ordering::Relaxed) {
            // The animation is over: leave the window out of the picture again.
            if !held() {
                let owed = OWED.swap(0, Ordering::Relaxed);
                if owed != 0 {
                    let _ = hide_from_capture(owed, true);
                    wake();
                }
            }
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut res: Option<IDXGIResource> = None;
            match self.dupl.AcquireNextFrame(100, &mut info, &mut res) {
                Ok(()) => {
                    lost = 0;
                    // 0: only the pointer moved. The pointer is not in the picture anyway.
                    // While it animates the window is in its own picture (and a moment after): keep
                    // the last one.
                    let until = HELD_UNTIL.load(Ordering::Relaxed);
                    if info.LastPresentTime != 0
                        && (until == 0 || now_ms() >= until + 100)
                        && let Some(frame) = res.as_ref().and_then(|r| r.cast::<ID3D11Texture2D>().ok())
                    {
                        let next = (published.load(Ordering::Relaxed) + 1) % RING;
                        self.ctx.CopyResource(&self.ring[next], &frame);
                        // What a window above ours covers is not behind the glass: keep the picture
                        // from before it came (the first picture has none to keep).
                        // One window over all the glass reads: the picture it sees can't have changed.
                        let mut hidden = false;
                        if total.load(Ordering::Relaxed) > 0 {
                            let last = &self.ring[published.load(Ordering::Relaxed)];
                            let [x, y] = self.origin;
                            let monitor = RECT { left: x, top: y, right: x + self.size[0] as i32, bottom: y + self.size[1] as i32 };
                            let [wx, wy, ww, wh] = [0, 1, 2, 3].map(|i| window[i].load(Ordering::Relaxed));
                            let player = RECT { left: wx, top: wy, right: wx + ww, bottom: wy + wh };
                            let reads = covered(player, monitor, MARGIN).filter(|_| ww > 0 && wh > 0);
                            for b in above(id.load(Ordering::Relaxed), monitor, player) {
                                hidden |= reads.as_ref().is_some_and(|r| holds(&b, r));
                                self.ctx.CopySubresourceRegion(&self.ring[next], 0, b.left, b.top, 0, last, 0, Some(&b));
                            }
                        }
                        // Published only when the GPU has really finished the copy.
                        self.ctx.End(&self.query);
                        self.ctx.Flush();
                        // The query writes TRUE (4 bytes) when the GPU got there; the call itself says
                        // "success" either way, so the answer is in `done`.
                        let mut done = 0i32;
                        for spin in 0..2000u32 {
                            let _ = self.ctx.GetData(&self.query, Some(&mut done as *mut i32 as *mut c_void), 4, 0);
                            if done != 0 {
                                break;
                            }
                            // A copy takes well under a millisecond; if it takes longer, sleep, don't spin.
                            if spin < 8 {
                                std::thread::yield_now();
                            } else {
                                std::thread::sleep(Duration::from_micros(150));
                            }
                        }
                        published.store(next, Ordering::Release);
                        total.fetch_add(1, Ordering::Relaxed);
                        if !hidden && self.touches_window(&mut rects, window) {
                            wake();
                        }
                    }
                    let _ = self.dupl.ReleaseFrame();
                }
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {}
                Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                    // A mode change, the lock screen, a full-screen game: look again in a moment.
                    nap(stop, Duration::from_millis(250));
                    if let Ok(d) = Self::duplicate(&self.output, &self.device) {
                        self.dupl = d;
                        lost = 0;
                    } else {
                        lost += 1;
                        if lost >= 5 {
                            // Monitor may have disconnected or resized in place: ask sync_capture to reopen it.
                            restart.store(true, Ordering::Relaxed);
                            wake();
                        }
                        nap(stop, Duration::from_millis(750));
                    }
                }
                Err(_) => std::thread::sleep(Duration::from_millis(100)),
            }
        }
    }

    /// Whether what changed in this picture is, or is near, the window.
    unsafe fn touches_window(&self, rects: &mut Vec<RECT>, window: &[AtomicI32; 4]) -> bool {
        let [wx, wy, ww, wh] = [0, 1, 2, 3].map(|i| window[i].load(Ordering::Relaxed));
        if ww <= 0 || wh <= 0 {
            return true;
        }
        let mut needed = 0u32;
        let bytes = (rects.len() * size_of::<RECT>()) as u32;
        if self.dupl.GetFrameDirtyRects(bytes, rects.as_mut_ptr(), &mut needed).is_err() {
            if needed as usize > rects.len() * size_of::<RECT>() {
                rects.resize(needed as usize / size_of::<RECT>() + 1, RECT::default());
                if self.dupl.GetFrameDirtyRects((rects.len() * size_of::<RECT>()) as u32, rects.as_mut_ptr(), &mut needed).is_err() {
                    return true;
                }
            } else {
                return true;
            }
        }
        let n = needed as usize / size_of::<RECT>();
        // Moved parts count too (a scrolled page): the whole picture is "touching" then.
        let (l, t, r, b) = (wx - MARGIN, wy - MARGIN, wx + ww + MARGIN, wy + wh + MARGIN);
        n == 0 || rects[..n].iter().any(|d| d.left < r && d.right > l && d.top < b && d.bottom > t)
    }
}

/// `RYM_ENGINE_CAPTURE_TEST=1`: looks at the screen for three seconds, opens the pictures on wgpu
/// and reads some pixels back, so the bridge between Direct3D 11 and 12 is proven without a window.
pub fn selftest() {
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = wgpu::Backends::DX12;
    let instance = wgpu::Instance::new(desc);
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).expect("no adapter");
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).expect("no device");
    let luid = adapter_luid(&device).expect("not a Direct3D 12 device");
    println!("adapter {} luid {:?}", adapter.get_info().name, luid);
    let frames = Arc::new(AtomicUsize::new(0));
    let f = frames.clone();
    let t0 = std::time::Instant::now();
    let started = Capture::start(luid, (100, 100), move || {
        f.fetch_add(1, Ordering::Relaxed);
    })
    .and_then(|mut s| loop {
        if let Some(r) = s.poll() {
            break r;
        }
        std::thread::sleep(Duration::from_millis(5));
    });
    let cap = match started {
        Ok(c) => c,
        Err(e) => {
            println!("capture failed: {e}");
            return;
        }
    };
    println!("started in {:?}: monitor {}x{} at {:?}", t0.elapsed(), cap.size[0], cap.size[1], cap.origin);
    let textures = match cap.import(&device) {
        Ok(t) => t,
        Err(e) => {
            println!("import failed: {e}");
            return;
        }
    };
    println!("imported {} textures into wgpu", textures.len());
    // Ask the capture to wake for changes anywhere (a zero window means "everything").
    cap.set_window(0, cap.origin[0], cap.origin[1], 0, 0);
    std::thread::sleep(Duration::from_secs(3));
    let idx = cap.published();
    let (w, h) = (cap.size[0], cap.size[1]);
    println!("{} pictures in 3 s ({:.1}/s); {} woke the window; newest in ring place {idx}", cap.total(), cap.total() as f32 / 3.0, frames.load(Ordering::Relaxed));
    // Read a 64x64 block from the middle of the newest picture back to the CPU.
    let (bx, by) = (w / 2 - 32, h / 2 - 32);
    let buf = device.create_buffer(&wgpu::BufferDescriptor { label: None, size: 256 * 64, usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo { texture: &textures[idx], mip_level: 0, origin: wgpu::Origin3d { x: bx, y: by, z: 0 }, aspect: wgpu::TextureAspect::All },
        wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: Some(64) } },
        wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
    );
    queue.submit([enc.finish()]);
    buf.slice(..).map_async(wgpu::MapMode::Read, |_| {});
    let _ = device.poll(wgpu::PollType::wait_indefinitely());
    let data = buf.slice(..).get_mapped_range().expect("mapped");
    let (mut sum, mut lit, mut distinct) = ([0u64; 3], 0u32, std::collections::HashSet::new());
    for y in 0..64usize {
        for x in 0..64usize {
            let o = y * 256 + x * 4;
            let (b, g, r) = (data[o] as u64, data[o + 1] as u64, data[o + 2] as u64);
            sum[0] += r;
            sum[1] += g;
            sum[2] += b;
            if r + g + b > 0 {
                lit += 1;
            }
            distinct.insert((data[o], data[o + 1], data[o + 2]));
        }
    }
    println!("middle 64x64: average rgb ({}, {}, {}), {lit}/4096 not black, {} different colours", sum[0] / 4096, sum[1] / 4096, sum[2] / 4096, distinct.len());
}

/// Until when ([`now_ms`]) the window is let into captures for Windows to animate it.
static HELD_UNTIL: AtomicU64 = AtomicU64::new(0);
/// The window to leave out again when that time is up; 0: none.
static OWED: AtomicIsize = AtomicIsize::new(0);

fn now_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// An animation is under way: don't leave the window out of captures yet.
pub fn held() -> bool {
    now_ms() < HELD_UNTIL.load(Ordering::Relaxed)
}

/// Windows animates a window from its picture, and one left out of captures has none: it just
/// jumps. Call before it is minimized, maximized, restored, hidden or closed.
pub fn let_animate(hwnd: isize) {
    HELD_UNTIL.store(now_ms() + 400, Ordering::Relaxed);
    let h = HWND(hwnd as *mut c_void);
    let mut got = 0u32;
    let excluded = unsafe { GetWindowDisplayAffinity(h, &mut got) }.is_ok() && got == WDA_EXCLUDEFROMCAPTURE.0;
    if excluded && hide_from_capture(hwnd, false).is_ok() {
        OWED.store(hwnd, Ordering::Relaxed);
        // Composed with the window back in it before the animation takes its picture.
        unsafe {
            let _ = DwmFlush();
        }
    }
}

/// Minimize, maximize, restore and close (SC_*; the low four bits are the system's own).
fn animates(command: usize) -> bool {
    matches!(command & 0xFFF0, 0xF020 | 0xF030 | 0xF120 | 0xF060)
}

/// The taskbar, Win+Down and Alt+F4 reach the window as commands, before Windows animates it.
/// Call once, on the window's own thread.
pub fn watch_system_commands(hwnd: isize) {
    unsafe extern "system" fn watch(h: HWND, msg: u32, w: WPARAM, l: LPARAM, _: usize, _: usize) -> LRESULT {
        if msg == WM_SYSCOMMAND && animates(w.0) {
            let_animate(h.0 as isize);
        }
        unsafe { DefSubclassProc(h, msg, w, l) }
    }
    unsafe {
        let _ = SetWindowSubclass(HWND(hwnd as *mut c_void), Some(watch), 1, 0);
    }
}

/// Hides the window from screenshots, recordings and screen sharing (and shows it again). The glass
/// looks at the screen WITHOUT the window; this is how it is left out of the picture. It is read
/// back, because if Windows says no the glass would see itself and wash out to white.
pub fn hide_from_capture(hwnd: isize, hide: bool) -> Result<(), String> {
    use windows::Win32::UI::WindowsAndMessaging::{SetWindowDisplayAffinity, WDA_NONE};
    unsafe {
        let h = HWND(hwnd as *mut c_void);
        SetWindowDisplayAffinity(h, if hide { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE }).map_err(|e| format!("SetWindowDisplayAffinity: {e}"))?;
        let mut got = 0u32;
        GetWindowDisplayAffinity(h, &mut got).map_err(|e| format!("GetWindowDisplayAffinity: {e}"))?;
        if (got == WDA_EXCLUDEFROMCAPTURE.0) != hide {
            return Err(format!("the window's capture setting is {got} after setting it to {}", if hide { "exclude" } else { "none" }));
        }
        Ok(())
    }
}

/// Shadows, and a fast drag, reach a little past a window's own box.
const SHADOW: i32 = 32;

/// `window` grown by `by` pixels, as a box of the captured monitor (None: not on it).
fn covered(window: RECT, monitor: RECT, by: i32) -> Option<D3D11_BOX> {
    let (left, top) = ((window.left - by).max(monitor.left), (window.top - by).max(monitor.top));
    let (right, bottom) = ((window.right + by).min(monitor.right), (window.bottom + by).min(monitor.bottom));
    (left < right && top < bottom).then(|| D3D11_BOX {
        left: (left - monitor.left) as u32,
        top: (top - monitor.top) as u32,
        front: 0,
        right: (right - monitor.left) as u32,
        bottom: (bottom - monitor.top) as u32,
        back: 1,
    })
}

fn holds(outer: &D3D11_BOX, inner: &D3D11_BOX) -> bool {
    outer.left <= inner.left && outer.top <= inner.top && outer.right >= inner.right && outer.bottom >= inner.bottom
}

/// A click-through window over the whole player (a game or recorder overlay) shows what is behind
/// it: masking it would freeze the whole picture.
fn is_overlay(exstyle: u32, window: &RECT, player: &RECT) -> bool {
    exstyle & (WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0) != 0
        && window.left <= player.left
        && window.top <= player.top
        && window.right >= player.right
        && window.bottom >= player.bottom
}

/// Where a window is seen, without its invisible resize border.
unsafe fn bounds(h: HWND) -> Option<RECT> {
    let mut r = RECT::default();
    let size = size_of::<RECT>() as u32;
    let seen = DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut RECT as *mut c_void, size).is_ok() || GetWindowRect(h, &mut r).is_ok();
    seen.then_some(r)
}

/// The boxes of the windows above `hwnd`: what they cover is in front of the glass, not behind it.
unsafe fn above(hwnd: isize, monitor: RECT, player: RECT) -> Vec<D3D11_BOX> {
    let mut out = Vec::new();
    let mut h = HWND(hwnd as *mut c_void);
    // Bounded: the order can change while it is walked.
    for _ in 0..500 {
        let Ok(next) = GetWindow(h, GW_HWNDPREV) else { break };
        h = next;
        if !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() {
            continue;
        }
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut c_void, 4);
        let Some(r) = bounds(h).filter(|_| cloaked == 0) else { continue };
        if !is_overlay(GetWindowLongPtrW(h, GWL_EXSTYLE) as u32, &r, &player) {
            out.extend(covered(r, monitor, SHADOW));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_above_is_masked_inside_the_monitor_shadow_included() {
        let monitor = RECT { left: 2560, top: 0, right: 5120, bottom: 1440 };
        let at = |left, top, right, bottom| covered(RECT { left, top, right, bottom }, monitor, SHADOW).map(|b| [b.left, b.top, b.right, b.bottom]);
        assert_eq!(at(2660, 100, 2760, 200), Some([68, 68, 232, 232]));
        assert_eq!(at(2500, 1400, 2600, 1500), Some([0, 1368, 72, 1440]));
        assert_eq!(at(100, 100, 900, 900), None, "on the other monitor");
    }

    #[test]
    fn only_a_click_through_window_over_the_whole_player_is_passed_over() {
        let player = RECT { left: 500, top: 300, right: 1500, bottom: 900 };
        let work_area = RECT { left: 0, top: 0, right: 2560, bottom: 1392 };
        let small = RECT { left: 10, top: 10, right: 600, bottom: 400 };
        let click_through = WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0;
        assert!(is_overlay(click_through, &work_area, &player));
        assert!(!is_overlay(click_through, &small, &player), "over a corner of it: a picture like any other");
        assert!(!is_overlay(0, &work_area, &player), "a maximized window");
    }

    /// Real windows, off every screen: the walk finds the ones above, only those, and passes over a
    /// click-through one that lies over the whole player even when it is smaller than the screen.
    #[test]
    fn the_walk_finds_the_windows_above_and_passes_over_a_click_through_one_on_the_player() {
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos, WINDOW_EX_STYLE, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP, WS_VISIBLE};
        use windows::core::w;
        unsafe {
            let make = |ex: WINDOW_EX_STYLE, x, wide| CreateWindowExW(ex | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, w!("STATIC"), None, WS_POPUP | WS_VISIBLE, x, -20_000, wide, 200, None, None, None, None).unwrap();
            let player = make(WINDOW_EX_STYLE(0), -20_000, 200);
            let window = make(WINDOW_EX_STYLE(0), -19_000, 200);
            let overlay = make(WS_EX_TRANSPARENT | WS_EX_LAYERED, -20_100, 400);
            // Top to bottom: the overlay, the window, the player.
            for (h, under) in [(window, overlay), (player, window)] {
                SetWindowPos(h, Some(under), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE).unwrap();
            }
            let monitor = RECT { left: -100_000, top: -100_000, right: -5_000, bottom: -5_000 };
            let count = |h: HWND| above(h.0 as isize, monitor, bounds(h).unwrap()).len();
            let found = [count(player), count(window), count(overlay)];
            for h in [player, window, overlay] {
                let _ = DestroyWindow(h);
            }
            // The player: the window only. The window: the overlay, which is nowhere over it.
            assert_eq!(found, [1, 1, 0]);
        }
    }

    #[test]
    fn a_player_wholly_under_one_window_needs_no_redraw() {
        let monitor = RECT { left: 0, top: 0, right: 2560, bottom: 1440 };
        let player = RECT { left: 500, top: 300, right: 1500, bottom: 900 };
        let reads = covered(player, monitor, MARGIN).unwrap();
        assert!(holds(&covered(RECT { left: 0, top: 0, right: 2560, bottom: 1392 }, monitor, SHADOW).unwrap(), &reads), "maximized over it");
        assert!(!holds(&covered(player, monitor, SHADOW).unwrap(), &reads), "its own size: the glass still reads around it");
    }

    #[test]
    fn a_start_nobody_waited_for_closes_its_handles() {
        use windows::Win32::System::Threading::{CreateEventW, OpenEventW, SYNCHRONIZATION_SYNCHRONIZE};
        use windows::core::HSTRING;
        // Named, so the check asks about the object: a closed handle's number is soon reused elsewhere.
        let names: [HSTRING; RING] = std::array::from_fn(|i| HSTRING::from(format!("rym-capture-test-{}-{i}", std::process::id())));
        let handles: [usize; RING] = std::array::from_fn(|i| unsafe { CreateEventW(None, false, false, &names[i]) }.unwrap().0 as usize);
        let (tx, rx) = std::sync::mpsc::channel();
        drop(rx);
        let _ = tx.send(Started { handles, size: [0; 2], origin: [0; 2] });
        for name in &names {
            assert!(unsafe { OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, name) }.is_err(), "{name} was left open");
        }
    }

    #[test]
    fn a_wait_ends_as_soon_as_the_capture_is_told_to_stop() {
        let stop = AtomicBool::new(true);
        let t = Instant::now();
        nap(&stop, Duration::from_secs(5));
        assert!(t.elapsed() < Duration::from_millis(200), "slept {:?}", t.elapsed());
        stop.store(false, Ordering::Relaxed);
        let t = Instant::now();
        nap(&stop, Duration::from_millis(120));
        assert!(t.elapsed() >= Duration::from_millis(120), "woke early: {:?}", t.elapsed());
    }

    #[test]
    fn a_slow_start_does_not_hold_the_caller() {
        let t = Instant::now();
        let mut starting = Starting::launch(|tx, _| {
            std::thread::sleep(Duration::from_millis(600));
            let _ = tx.send(Err("no screen".into()));
        })
        .unwrap();
        assert!(t.elapsed() < Duration::from_millis(300), "launch waited {:?}", t.elapsed());
        assert!(starting.poll().is_none());
        std::thread::sleep(Duration::from_millis(900));
        assert_eq!(starting.poll().and_then(Result::err).as_deref(), Some("no screen"));
    }

    #[test]
    fn a_start_that_takes_too_long_is_given_up_and_told_to_stop() {
        let (seen, saw) = channel();
        let mut starting = Starting::launch(move |_tx, s| {
            while !s.stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(5));
            }
            let _ = seen.send(());
        });
        let starting = starting.as_mut().unwrap();
        starting.deadline = Instant::now();
        assert!(starting.poll().is_some_and(|r| r.is_err()));
        drop(std::mem::replace(starting, Starting::launch(|_, _| {}).unwrap()));
        assert!(saw.recv_timeout(Duration::from_secs(2)).is_ok(), "the worker was not told to stop");
    }
}

#[cfg(test)]
mod animation_tests {
    #[test]
    fn the_window_is_let_back_for_windows_to_animate() {
        use super::{animates, held, let_animate};
        // SC_MINIMIZE, SC_MAXIMIZE (also from a double press on a title, low bits set), SC_RESTORE, SC_CLOSE.
        for command in [0xF020, 0xF030, 0xF032, 0xF120, 0xF060] {
            assert!(animates(command), "{command:#x}");
        }
        // Moving and sizing are not animated, and the picture must stay live for them.
        assert!(!animates(0xF010) && !animates(0xF000));
        assert!(!held());
        let_animate(0);
        assert!(held());
    }
}
