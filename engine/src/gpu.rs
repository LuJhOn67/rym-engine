//! A window's surface, device and queue, set up the way the glass needs them.

/// What [`open`] made. The surface is not configured yet: `surface.configure(&device, &config)`.
pub struct Opened {
    pub surface: wgpu::Surface<'static>,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub config: wgpu::SurfaceConfiguration,
    /// The card (or software adapter) that was picked.
    pub adapter: wgpu::AdapterInfo,
    /// For more windows on the same device.
    pub instance: wgpu::Instance,
    pub handle: wgpu::Adapter,
}

/// `window` is anything wgpu can draw into, such as an `Arc<winit::window::Window>`.
///
/// `RYM_ENGINE_SOFTWARE=1` picks the software adapter; `RYM_ENGINE_FIFO=1` keeps vsync.
///
/// # Panics
/// With no graphics card and no software adapter there is nothing to draw with.
pub fn open<W>(window: W, width: u32, height: u32) -> Opened
where
    W: Clone + Into<wgpu::SurfaceTarget<'static>>,
{
    // DirectX 12 on Windows: about 70 MB less RAM than Vulkan on the same card.
    // Falls back to a software adapter (e.g. Microsoft WARP) if no hardware GPU is available,
    // or when `RYM_ENGINE_SOFTWARE=1` is set.
    let force_sw = std::env::var_os("RYM_ENGINE_SOFTWARE").is_some();
    let make_instance = |backends| {
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = backends;
        // DirectComposition (`DxgiFromVisual`) enables true PreMultiplied per-pixel alpha
        // on Windows DX12 so Windows Acrylic/Mica desktop glass shows through the window.
        desc.backend_options.dx12.presentation_system = wgpu::Dx12SwapchainKind::DxgiFromVisual;
        wgpu::Instance::new(desc.with_env())
    };
    // One backend first: trying them all also starts OpenGL, whose memory stays for good.
    let preferred = if cfg!(windows) {
        wgpu::Backends::DX12
    } else if cfg!(target_os = "linux") {
        wgpu::Backends::VULKAN
    } else {
        wgpu::Backends::all()
    };
    let mut instance = make_instance(preferred);
    let mut surface = instance.create_surface(window.clone()).ok();
    let pick = |inst: &wgpu::Instance, surf: &wgpu::Surface<'static>, fallback: bool| {
        pollster::block_on(inst.request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: Some(surf),
            force_fallback_adapter: fallback,
            ..Default::default()
        }))
        .ok()
    };
    let found = surface.as_ref().and_then(|surf| {
        if force_sw { pick(&instance, surf, true) } else { pick(&instance, surf, false).or_else(|| pick(&instance, surf, true)) }
    });
    let adapter = match found {
        Some(a) => a,
        None => {
            let fallback_inst = make_instance(wgpu::Backends::all());
            let surf = fallback_inst.create_surface(window.clone()).unwrap();
            let found = pick(&fallback_inst, &surf, false)
                .or_else(|| pick(&fallback_inst, &surf, true))
                .expect("no graphics or software adapter");
            instance = fallback_inst;
            surface = Some(surf);
            found
        }
    };
    let surface = surface.expect("an adapter was picked for it");
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).expect("no graphics device");
    let mut config = surface.get_default_config(&adapter, width.max(1), height.max(1)).unwrap();
    let caps = surface.get_capabilities(&adapter);
    if caps.alpha_modes.contains(&wgpu::CompositeAlphaMode::PreMultiplied) {
        config.alpha_mode = wgpu::CompositeAlphaMode::PreMultiplied;
    } else if caps.alpha_modes.contains(&wgpu::CompositeAlphaMode::PostMultiplied) {
        config.alpha_mode = wgpu::CompositeAlphaMode::PostMultiplied;
    }
    // Mailbox: a resize swaps buffers without waiting on vsync, so dragging an edge
    // stalls about half as long as with Fifo (varies run to run).
    if caps.present_modes.contains(&wgpu::PresentMode::Mailbox) && std::env::var_os("RYM_ENGINE_FIFO").is_none() {
        config.present_mode = wgpu::PresentMode::Mailbox;
    }
    let info = adapter.get_info();
    Opened { surface, device, queue, config, adapter: info, instance, handle: adapter }
}
