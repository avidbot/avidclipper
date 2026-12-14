#[path = "video.rs"]
mod video;
#[cfg(test)]
use avidclipper::{H, W};
use video::Converter;

use windows::{
    core::{factory, Interface, Result},
    Graphics::{
        Capture::*,
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
    },
    Win32::{
        Foundation::{HMODULE, HWND},
        Graphics::{Direct3D::D3D_DRIVER_TYPE_HARDWARE, Direct3D11::*, Dxgi::IDXGIDevice},
        System::WinRT::{Direct3D11::*, Graphics::Capture::IGraphicsCaptureItemInterop},
    },
};
pub struct Capture {
    session: GraphicsCaptureSession,
    pool: Direct3D11CaptureFramePool,
    reader: Reader,
    size: windows::Graphics::SizeInt32,
    rt: IDirect3DDevice,
}
const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;
impl Capture {
    pub unsafe fn new(h: HWND) -> Result<Self> {
        let (mut dev, mut ctx) = (None, None);
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE(0),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut dev),
            None,
            Some(&mut ctx),
        )?;
        let dev = dev.unwrap();
        let ctx = ctx.unwrap();
        let rt: IDirect3DDevice =
            CreateDirect3D11DeviceFromDXGIDevice(&dev.cast::<IDXGIDevice>()?)?.cast()?;
        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let item: GraphicsCaptureItem = interop.CreateForWindow(h)?;
        let size = item.Size()?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&rt, FORMAT, 2, size)?;
        let session = pool.CreateCaptureSession(&item)?;
        session.StartCapture()?;
        Ok(Self {
            session,
            pool,
            reader: Reader::new(dev, ctx),
            rt,
            size,
        })
    }
    pub unsafe fn grab(&mut self) -> Result<Option<&mut Vec<u32>>> {
        let Ok(frame) = self.pool.TryGetNextFrame() else {
            return self.reader.poll();
        };
        let size = frame.ContentSize()?;
        if size.Width <= 0 || size.Height <= 0 {
            return Ok(None);
        }
        if size != self.size {
            frame.Close()?;
            self.pool.Recreate(&self.rt, FORMAT, 2, size)?;
            self.size = size;
            self.reader.reset();
            return Ok(None);
        }
        let src: ID3D11Texture2D = frame
            .Surface()?
            .cast::<IDirect3DDxgiInterfaceAccess>()?
            .GetInterface()?;
        let result = self.reader.submit(src);
        frame.Close()?;
        result?;
        self.reader.poll()
    }
}
impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

struct Reader {
    fmt: avidclipper::Format,
    direct: bool,
    latest: Option<ID3D11Texture2D>,
    probe: u32,
    dev: ID3D11Device,
    ctx: ID3D11DeviceContext,
    converter: Option<Converter>,
    staging: [Option<ID3D11Texture2D>; 2],
    head: usize,
    pending: usize,
    height: u32,
    pixels: Vec<u32>,
    columns: Vec<usize>,
    source_width: u32,
}
impl Reader {
    fn new(dev: ID3D11Device, ctx: ID3D11DeviceContext) -> Self {
        Self {
            dev,
            ctx,
            fmt: crate::SESSION.get(),
            converter: None,
            staging: [None, None],
            direct: false,
            latest: None,
            probe: 0,
            head: 0,
            pending: 0,
            height: 0,
            columns: Vec::new(),
            source_width: 0,
            pixels: Vec::new(),
        }
    }
    fn reset(&mut self) {
        self.staging = [None, None];
        self.source_width = 0;
        self.height = 0;
        self.converter = None;
        self.pending = 0;
        self.head = 0;
    }
    // Submit a GPU copy and release the capture frame before reading any pixels.
    unsafe fn submit(&mut self, src: ID3D11Texture2D) -> Result<()> {
        let fmt = self.fmt;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        src.GetDesc(&mut desc);
        if desc.Width == 0 || desc.Height == 0 {
            return Ok(());
        }
        if (self.source_width, self.height) != (desc.Width, desc.Height) {
            self.reset();
            if desc.Format == Common::DXGI_FORMAT_B8G8R8A8_UNORM
                && desc.SampleDesc.Count == 1
                && desc.Width >= 16
                && desc.Height >= 16
            {
                self.converter =
                    Converter::new(&self.dev, &self.ctx, desc.Width, desc.Height, fmt).ok();
            }
            self.columns = (0..fmt.width)
                .map(|x| x * desc.Width as usize / fmt.width)
                .collect();
            self.source_width = desc.Width;
            self.height = desc.Height;
        }
        if self.pending == 2 {
            return Ok(());
        }
        let src = if let Some(ref converter) = self.converter {
            match converter.convert(&src) {
                Ok(surface) => {
                    surface.GetDesc(&mut desc);
                    surface
                }
                Err(_) => {
                    self.converter = None;
                    self.staging = [None, None];
                    self.head = 0;
                    self.pending = 0;
                    src
                }
            }
        } else {
            src
        };
        if self.direct && self.converter.is_some() {
            let mut tex = None;
            self.dev.CreateTexture2D(&desc, None, Some(&mut tex))?;
            let tex = tex.unwrap();
            self.ctx.CopyResource(&tex, &src);
            self.latest = Some(tex);
            self.probe = (self.probe + 1) % 12;
            if self.probe != 1 {
                return Ok(());
            }
        }
        let slot = &mut self.staging[(self.head + self.pending) % 2];
        if slot.is_none() {
            desc.Usage = D3D11_USAGE_STAGING;
            desc.BindFlags = 0;
            desc.MiscFlags = 0;
            desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            self.dev.CreateTexture2D(&desc, None, Some(slot))?;
        }
        self.ctx.CopyResource(slot.as_ref().unwrap(), &src);
        self.ctx.Flush();
        self.pending += 1;
        Ok(())
    }
    unsafe fn poll(&mut self) -> Result<Option<&mut Vec<u32>>> {
        let fmt = self.fmt;
        if self.pending == 0 {
            return Ok(None);
        }
        let buf = self.staging[self.head].as_ref().unwrap();
        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
        if let Err(e) = self.ctx.Map(
            buf,
            0,
            D3D11_MAP_READ,
            D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
            Some(&mut m),
        ) {
            if e.code() == DXGI_ERROR_WAS_STILL_DRAWING {
                return Ok(None);
            }
            return Err(e);
        }
        if self.converter.is_some() {
            self.pixels.resize(fmt.words(), 0);
            let dest = self.pixels.as_mut_ptr().cast::<u8>();
            if m.RowPitch as usize == fmt.width {
                std::ptr::copy_nonoverlapping(
                    m.pData.cast::<u8>(),
                    dest,
                    fmt.width * fmt.height * 3 / 2,
                );
            } else {
                for y in 0..fmt.height * 3 / 2 {
                    std::ptr::copy_nonoverlapping(
                        m.pData.cast::<u8>().add(y * m.RowPitch as usize),
                        dest.add(y * fmt.width),
                        fmt.width,
                    );
                }
            }
        } else {
            self.pixels.resize(fmt.width * fmt.height, 0);
            for y in 0..fmt.height {
                let row = m
                    .pData
                    .cast::<u8>()
                    .add(
                        (fmt.height - 1 - y) * self.height as usize / fmt.height
                            * m.RowPitch as usize,
                    )
                    .cast::<u32>();
                if self.source_width as usize == fmt.width {
                    std::ptr::copy_nonoverlapping(
                        row,
                        self.pixels.as_mut_ptr().add(y * fmt.width),
                        fmt.width,
                    );
                    continue;
                }
                for (dst, &src) in self.pixels[y * fmt.width..(y + 1) * fmt.width]
                    .iter_mut()
                    .zip(&self.columns)
                {
                    *dst = *row.add(src);
                }
            }
        }
        self.ctx.Unmap(buf, 0);
        self.head = 1 - self.head;
        self.pending -= 1;

        Ok(Some(&mut self.pixels))
    }
}
use windows::Win32::Graphics::{Direct3D::D3D_DRIVER_TYPE_UNKNOWN, Dxgi::*, Gdi::*};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowRect, IsIconic};
pub unsafe fn fullscreen(h: HWND) -> Option<HMONITOR> {
    if GetForegroundWindow() != h || IsIconic(h).as_bool() {
        return None;
    }
    let monitor = MonitorFromWindow(h, MONITOR_DEFAULTTONULL);
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let mut rect = windows::Win32::Foundation::RECT::default();
    GetWindowRect(h, &mut rect).ok()?;
    if !GetMonitorInfoW(monitor, &mut info).as_bool() {
        return None;
    }
    let r = info.rcMonitor;
    (rect.left <= r.left + 2
        && rect.top <= r.top + 2
        && rect.right >= r.right - 2
        && rect.bottom >= r.bottom - 2)
        .then_some(monitor)
}
fn region(
    client: windows::Win32::Foundation::RECT,
    screen: windows::Win32::Foundation::RECT,
) -> Option<D3D11_BOX> {
    if client.left < screen.left
        || client.top < screen.top
        || client.right > screen.right
        || client.bottom > screen.bottom
        || client.right <= client.left
        || client.bottom <= client.top
    {
        return None;
    }
    Some(D3D11_BOX {
        left: (client.left - screen.left) as _,
        top: (client.top - screen.top) as _,
        right: (client.right - screen.left) as _,
        bottom: (client.bottom - screen.top) as _,
        front: 0,
        back: 1,
    })
}
pub struct Desktop {
    windowed: bool,
    crop: Option<(u32, u32, ID3D11Texture2D)>,
    reader: Reader,
    dup: IDXGIOutputDuplication,
    monitor: HMONITOR,
    h: HWND,
}
impl Desktop {
    pub unsafe fn new(h: HWND, monitor: HMONITOR) -> Result<Self> {
        Self::start(h, monitor, false)
    }
    pub unsafe fn client(h: HWND) -> Result<Self> {
        Self::start(h, MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), true)
    }
    unsafe fn start(h: HWND, monitor: HMONITOR, windowed: bool) -> Result<Self> {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        for i in 0.. {
            let adapter = factory.EnumAdapters1(i)?;
            for j in 0.. {
                let Ok(output) = adapter.EnumOutputs(j) else {
                    break;
                };
                let mut desc = DXGI_OUTPUT_DESC::default();
                output.GetDesc(&mut desc)?;
                if desc.Monitor != monitor {
                    continue;
                }
                let (mut dev, mut ctx) = (None, None);
                let base: IDXGIAdapter = adapter.cast()?;
                D3D11CreateDevice(
                    &base,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    HMODULE(0),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut dev),
                    None,
                    Some(&mut ctx),
                )?;
                let dev = dev.unwrap();
                let _ = dev.cast::<IDXGIDevice>()?.SetGPUThreadPriority(-2);
                let dup = output
                    .cast::<IDXGIOutput5>()
                    .and_then(|o| {
                        o.DuplicateOutput1(&dev, 0, &[Common::DXGI_FORMAT_B8G8R8A8_UNORM])
                    })
                    .or_else(|_| output.cast::<IDXGIOutput1>()?.DuplicateOutput(&dev))?;
                return Ok(Self {
                    reader: Reader::new(dev, ctx.unwrap()),
                    windowed,
                    crop: None,
                    dup,
                    monitor,
                    h,
                });
            }
        }
        Err(DXGI_ERROR_NOT_FOUND.into())
    }
    unsafe fn area(&self) -> Option<D3D11_BOX> {
        use windows::Win32::Foundation::{POINT, RECT};
        if GetForegroundWindow() != self.h || IsIconic(self.h).as_bool() {
            return None;
        }
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(self.monitor, &mut info).as_bool() {
            return None;
        }
        let mut r = RECT::default();
        super::GetClientRect(self.h, &mut r).ok()?;
        let mut pt = POINT::default();
        if !ClientToScreen(self.h, &mut pt).as_bool() {
            return None;
        }
        region(
            RECT {
                left: pt.x,
                top: pt.y,
                right: pt.x + r.right,
                bottom: pt.y + r.bottom,
            },
            info.rcMonitor,
        )
    }
    unsafe fn submit_area(&mut self, src: ID3D11Texture2D, area: Option<D3D11_BOX>) -> Result<()> {
        let Some(b) = area else {
            return self.reader.submit(src);
        };
        let (w, h) = (b.right - b.left, b.bottom - b.top);
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        src.GetDesc(&mut desc);
        if b.right > desc.Width || b.bottom > desc.Height {
            return Err(DXGI_ERROR_ACCESS_LOST.into());
        }
        if self
            .crop
            .as_ref()
            .is_none_or(|(x, y, _)| (*x, *y) != (w, h))
        {
            desc.Width = w;
            desc.Height = h;
            desc.MiscFlags = 0;
            desc.BindFlags = D3D11_BIND_RENDER_TARGET.0 as _;
            let mut tex = None;
            self.reader
                .dev
                .CreateTexture2D(&desc, None, Some(&mut tex))?;
            self.crop = Some((w, h, tex.unwrap()));
        }
        let tex = &self.crop.as_ref().unwrap().2;
        self.reader
            .ctx
            .CopySubresourceRegion(tex, 0, 0, 0, 0, &src, 0, Some(&b));
        self.reader.submit(tex.clone())
    }
    unsafe fn grab(&mut self) -> Result<Option<&mut Vec<u32>>> {
        let area = if self.windowed {
            Some(self.area().ok_or(DXGI_ERROR_ACCESS_LOST)?)
        } else {
            None
        };
        if !self.windowed && fullscreen(self.h) != Some(self.monitor) {
            return Err(DXGI_ERROR_ACCESS_LOST.into());
        }
        let mut frame = None;
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        if let Err(e) = self.dup.AcquireNextFrame(0, &mut info, &mut frame) {
            if e.code() == DXGI_ERROR_WAIT_TIMEOUT {
                return self.reader.poll();
            }
            return Err(e);
        }
        let queued = match frame {
            Some(resource) if info.LastPresentTime != 0 => resource
                .cast::<ID3D11Texture2D>()
                .and_then(|tex| self.submit_area(tex, area)),
            _ => Ok(()),
        };
        self.dup.ReleaseFrame()?;
        queued?;
        if (self.windowed && self.area() != area)
            || (!self.windowed && fullscreen(self.h) != Some(self.monitor))
        {
            return Err(DXGI_ERROR_ACCESS_LOST.into());
        }
        self.reader.poll()
    }
}
pub enum Source {
    Window(Capture),
    Screen(Desktop),
}
impl Source {
    fn reader(&mut self) -> &mut Reader {
        match self {
            Self::Window(w) => &mut w.reader,
            Self::Screen(s) => &mut s.reader,
        }
    }
    pub fn device(&mut self) -> ID3D11Device {
        self.reader().dev.clone()
    }
    pub fn enable(&mut self, on: bool) {
        self.reader().direct = on;
    }
    pub fn incompatible(&mut self) -> bool {
        let r = self.reader();
        r.source_width != 0 && r.converter.is_none()
    }
    pub fn take(&mut self) -> Option<ID3D11Texture2D> {
        self.reader().latest.take()
    }
    pub unsafe fn grab(&mut self) -> Result<Option<&mut Vec<u32>>> {
        match self {
            Self::Window(w) => w.grab(),
            Self::Screen(s) => s.grab(),
        }
    }
    pub fn name(&self) -> &'static str {
        match self {
            Self::Window(c) if c.reader.converter.is_some() => "WGC NV12",
            Self::Screen(c) if c.reader.converter.is_some() => "DXGI NV12",
            Self::Window(_) => "WGC",
            Self::Screen(_) => "DXGI",
        }
    }
}

#[test]
fn dxgi_init() {
    unsafe {
        let monitor = MonitorFromWindow(HWND(0), MONITOR_DEFAULTTOPRIMARY);
        match Desktop::new(HWND(0), monitor) {
            Ok(_) => println!("DXGI duplication initialized"),
            Err(e) => println!("DXGI unavailable in test session: {e:?}"),
        }
    }
}

#[test]
fn staged_readback() -> Result<()> {
    use windows::Win32::Graphics::{Direct3D::D3D_DRIVER_TYPE_WARP, Dxgi::Common::*};
    unsafe {
        let (mut device, mut context) = (None, None);
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_WARP,
            HMODULE(0),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )?;
        let mut reader = Reader::new(device.unwrap(), context.unwrap());
        let desc = D3D11_TEXTURE2D_DESC {
            Width: 2,
            Height: 2,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            ..Default::default()
        };
        for n in [1u32, 10] {
            let pixels = [n, n + 1, n + 2, n + 3];
            let data = D3D11_SUBRESOURCE_DATA {
                pSysMem: pixels.as_ptr().cast(),
                SysMemPitch: 8,
                SysMemSlicePitch: 16,
            };
            let mut tex = None;
            reader
                .dev
                .CreateTexture2D(&desc, Some(&data), Some(&mut tex))?;
            reader.submit(tex.unwrap())?;
        }
        for n in [1u32, 10] {
            let start = std::time::Instant::now();
            loop {
                if let Some(p) = reader.poll()? {
                    assert_eq!((p[0], p[W * H - 1]), (n + 2, n + 1));
                    break;
                }
                assert!(start.elapsed().as_secs() < 3);
                std::thread::yield_now();
            }
        }
        assert!(reader.poll()?.is_none());
    }
    Ok(())
}

#[test]
#[ignore = "requires a hardware D3D11 adapter"]
fn render_to_mp4() -> std::result::Result<(), Box<dyn std::error::Error>> {
    use super::{mp4, native, render};
    use avidclipper::Replay;
    use std::{
        sync::Arc,
        thread,
        time::{Duration, Instant},
    };
    use windows::Win32::Graphics::Dxgi::Common::*;
    let _timer = super::Timer(unsafe { super::timeBeginPeriod(1) == 0 });

    let mut timeline = render::Timeline::default();
    let mut ring = Replay::new(2, 60);
    if let Ok(h) = std::env::var("CLIP_TEST_HEIGHT") {
        ring.format = avidclipper::Format::new(h.parse()?, 0);
        super::SESSION.set(ring.format);
    }
    let mut textures = vec![];
    let mut reader = unsafe {
        let (mut device, mut context) = (None, None);
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE(0),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )?;
        let dev = device.unwrap();
        let desc = D3D11_TEXTURE2D_DESC {
            Width: W as _,
            Height: H as _,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            ..Default::default()
        };
        for t in 0..6 {
            let pixels: Vec<u32> = (0..W * H)
                .map(|i| {
                    let x = i % W;
                    let y = i / W;
                    0xff000000 | (((((x + t * 13) / 8) ^ (y / 8)) * 0x031f53) & 0xffffff) as u32
                })
                .collect();
            let data = D3D11_SUBRESOURCE_DATA {
                pSysMem: pixels.as_ptr().cast(),
                SysMemPitch: W as u32 * 4,
                SysMemSlicePitch: 0,
            };
            let mut tex = None;
            dev.CreateTexture2D(&desc, Some(&data), Some(&mut tex))?;
            textures.push(tex.unwrap());
        }
        Reader::new(dev, context.unwrap())
    };
    let direct = std::env::var_os("CLIP_DIRECT").is_some();
    let mut pipe = native::Pipeline::with_device(60, true, direct.then(|| reader.dev.clone()))?;
    let mut got = 0;
    let mut sent = 0;
    let start = Instant::now();
    #[link(name = "kernel32")]
    extern "system" {
        fn GetProcessTimes(h: isize, c: *mut u64, e: *mut u64, k: *mut u64, u: *mut u64) -> i32;
        fn GetCurrentProcess() -> isize;
    }
    let cpu = || unsafe {
        let (mut c, mut e, mut k, mut u) = (0, 0, 0, 0);
        assert_ne!(
            GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u),
            0
        );
        (k + u) as f64 / 10000.
    };
    let mut baseline = cpu();
    let mut steady = start;
    while got < 185 {
        if pipe.ready() && sent < got + 12 {
            unsafe {
                reader.direct = pipe.direct.load(super::Acquire);
                if reader.pending < 2 {
                    reader.submit(textures[sent % 6].clone())?;
                }
                let emit = if reader.direct {
                    let _ = reader.poll()?;
                    if let Some(tex) = reader.latest.take() {
                        pipe.texture(tex)?;
                        true
                    } else {
                        false
                    }
                } else if let Some(p) = reader.poll()? {
                    pipe.swap_frame(p)?;
                    true
                } else {
                    false
                };
                if emit {
                    timeline.tick(true, Arc::from([0u8; 3200]));
                    if sent % 29 == 0 {
                        timeline.tick(false, Arc::from([0u8; 3200]));
                    }
                    sent += 1;
                }
            }
        }
        let n = timeline.present(&mut ring, || pipe.poll())? as usize;
        if got < 5 && got + n >= 5 {
            baseline = cpu();
            steady = Instant::now();
        }
        got += n;
        if n == 0 {
            thread::sleep(Duration::from_millis(1))
        }
        assert!(start.elapsed() < Duration::from_secs(30));
    }
    println!(
        "direct={} CPU ms/frame {:.3}",
        reader.direct,
        (cpu() - baseline) / (got - 5) as f64
    );
    let clip = ring.snapshot();
    assert!(clip.duration() >= 2.);
    println!(
        "GPU conversion: {}, hardware: {}, steady {:.1} fps",
        reader.converter.is_some(),
        pipe.hardware.load(super::Acquire),
        (got - 5) as f64 / steady.elapsed().as_secs_f64()
    );
    let path = std::path::PathBuf::from(format!("render-test-{}.mp4", std::process::id()));
    let t = Instant::now();
    mp4::export(&clip, &path)?;
    println!(
        "{} {:.3}s export {:?}",
        path.display(),
        clip.duration(),
        t.elapsed()
    );
    Ok(())
}

#[test]
#[ignore = "opens a temporary fullscreen OpenGL window"]
fn fullscreen_gl() {
    use std::time::{Duration, Instant};
    use windows::{
        core::{w, PCWSTR},
        Win32::UI::WindowsAndMessaging::*,
    };
    #[link(name = "gdi32")]
    extern "system" {
        fn ChoosePixelFormat(dc: isize, pfd: *const u32) -> i32;
        fn SetPixelFormat(dc: isize, i: i32, pfd: *const u32) -> i32;
        fn SwapBuffers(dc: isize) -> i32;
    }
    #[link(name = "opengl32")]
    extern "system" {
        fn wglCreateContext(dc: isize) -> isize;
        fn wglMakeCurrent(dc: isize, rc: isize) -> i32;
        fn wglDeleteContext(rc: isize) -> i32;
        fn glClearColor(r: f32, g: f32, b: f32, a: f32);
        fn glClear(mask: u32);
    }
    struct Guard(HWND, HDC, isize);
    impl Drop for Guard {
        fn drop(&mut self) {
            unsafe {
                wglMakeCurrent(0, 0);
                if self.2 != 0 {
                    wglDeleteContext(self.2);
                }
                ReleaseDC(self.0, self.1);
                let _ = DestroyWindow(self.0);
                ChangeDisplaySettingsW(None, CDS_TYPE(0));
            }
        }
    }
    unsafe {
        let _ = SetProcessDPIAware();
        let mut mode = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        assert!(EnumDisplaySettingsW(PCWSTR::null(), ENUM_CURRENT_SETTINGS, &mut mode).as_bool());
        mode.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_BITSPERPEL | DM_DISPLAYFREQUENCY;
        assert_eq!(
            ChangeDisplaySettingsW(Some(&mode), CDS_FULLSCREEN),
            DISP_CHANGE_SUCCESSFUL
        );
        let h = CreateWindowExW(
            Default::default(),
            w!("STATIC"),
            w!("avidclipper OpenGL test"),
            WS_POPUP | WS_VISIBLE,
            0,
            0,
            mode.dmPelsWidth as _,
            mode.dmPelsHeight as _,
            None,
            None,
            None,
            None,
        );
        let dc = GetDC(h);
        let mut guard = Guard(h, dc, 0);
        assert_ne!(h.0, 0);
        let _ = SetForegroundWindow(h);
        let mut pfd = [0u32; 10];
        pfd[0] = 40 | (1 << 16);
        pfd[1] = 0x25;
        pfd[2] = 24 << 8;
        let format = ChoosePixelFormat(dc.0, pfd.as_ptr());
        assert!(format > 0 && SetPixelFormat(dc.0, format, pfd.as_ptr()) != 0);
        guard.2 = wglCreateContext(dc.0);
        assert!(guard.2 != 0 && wglMakeCurrent(dc.0, guard.2) != 0);
        let mut msg = MSG::default();
        let mut source = None;
        let mut encoder = None;
        let mut encoded = 0;
        let mut checks = 0;
        let _timer = super::Timer(super::timeBeginPeriod(1) == 0);
        let mut watch = super::focus::Watch::new();
        let start = Instant::now();
        let mut min = 255;
        let mut max = 0;
        let mut count = 0;
        while start.elapsed() < Duration::from_secs(6) {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
            let t = start.elapsed().as_secs_f32();
            let c = 0.32 + 0.23 * (t * 4.).sin();
            glClearColor(c, c, c, 1.);
            glClear(0x4000);
            SwapBuffers(dc.0);
            if t < 0.25 {
                continue;
            }
            let Some(m) = fullscreen(h) else {
                if source.is_none() && t < 1.5 {
                    std::thread::sleep(Duration::from_millis(20));
                    continue;
                }
                break;
            };
            if source.is_none() {
                source = super::focus::open(h, m, false);
                if let Some(g) = source.as_mut() {
                    encoder = Some(
                        super::native::Pipeline::with_device(60, true, Some(g.device())).unwrap(),
                    );
                }
            }
            if let (Some(g), Some(pipe)) = (source.as_mut(), encoder.as_mut()) {
                while pipe.poll().unwrap().is_some() {
                    encoded += 1;
                }
                if !pipe.ready() {
                    std::thread::sleep(Duration::from_millis(4));
                    continue;
                }
                assert!(pipe.direct.load(super::Acquire));
                g.enable(true);
                if let Some(p) = g.grab().unwrap() {
                    watch.observe(p);
                    let luma = if p.len() == super::native::NV12_WORDS {
                        p[W * H / 8] as u8
                    } else {
                        p[W * H / 2] as u8
                    };
                    min = min.min(luma);
                    max = max.max(luma);
                    checks += 1;
                }
                if let Some(t) = g.take() {
                    pipe.texture(t).unwrap();
                    count += 1;
                }
            }
            if encoded >= 60 && max > min && max - min > 65 {
                break;
            }
            std::thread::sleep(Duration::from_millis(6));
        }
        println!(
            "OpenGL capture {:?}, frames {count}, encoded {encoded}, probes {checks}, range {min}..{max}",
            source.as_ref().map(Source::name)
        );
        assert!(watch.valid && encoded >= 10 && max - min > 50);
    }
}

#[test]
fn crop_bounds() {
    use windows::Win32::Foundation::RECT;
    let m = RECT {
        left: -1920,
        top: 0,
        right: 0,
        bottom: 1080,
    };
    let mut r = RECT {
        left: -1800,
        top: 60,
        right: -200,
        bottom: 960,
    };
    let b = region(r, m).unwrap();
    assert_eq!((b.left, b.top, b.right, b.bottom), (120, 60, 1720, 960));
    r.right = 1;
    assert!(region(r, m).is_none());
}
