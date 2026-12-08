use std::mem::ManuallyDrop;
use std::thread;
use std::time::{Duration, Instant};

use playback_core::{Error, Result};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_QUEUE_DESC, D3D12_FENCE_FLAG_NONE,
    D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_UPLOAD,
    D3D12_PLACED_SUBRESOURCE_FOOTPRINT, D3D12_RANGE, D3D12_RESOURCE_BARRIER,
    D3D12_RESOURCE_BARRIER_0, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
    D3D12_RESOURCE_BARRIER_FLAG_NONE, D3D12_RESOURCE_BARRIER_TYPE_TRANSITION, D3D12_RESOURCE_DESC,
    D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_STATE_COPY_DEST,
    D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATES,
    D3D12_RESOURCE_TRANSITION_BARRIER, D3D12_SUBRESOURCE_FOOTPRINT, D3D12_TEXTURE_COPY_LOCATION,
    D3D12_TEXTURE_COPY_LOCATION_0, D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
    D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, D3D12_TEXTURE_DATA_PITCH_ALIGNMENT,
    D3D12_TEXTURE_LAYOUT_ROW_MAJOR, D3D12CreateDevice, ID3D12CommandAllocator, ID3D12CommandList,
    ID3D12CommandQueue, ID3D12Device, ID3D12Fence, ID3D12GraphicsCommandList, ID3D12PipelineState,
    ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, DXGI_MWA_NO_ALT_ENTER, DXGI_PRESENT,
    DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIAdapter, IDXGIFactory4,
    IDXGIOutput, IDXGISwapChain3,
};
use windows::core::{IUnknown, Interface};
use windows_surface::supported_size;

use crate::backend;

const BUFFER_COUNT: usize = 2;
const FENCE_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Copy)]
pub(crate) enum Adapter {
    Hardware,
    Warp,
}

pub(crate) struct Graphics {
    frames: Option<[Frame; BUFFER_COUNT]>,
    chain: IDXGISwapChain3,
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    device: ID3D12Device,
    layout: Layout,
    serial: u64,
}

impl Graphics {
    pub(crate) fn new(window: HWND, size: (u32, u32), adapter: Adapter) -> Result<Self> {
        let layout = Layout::new(size)?;
        // SAFETY: Create a factory without debug flags. The result is a scoped
        // COM reference and needs no host-supplied pointers.
        let factory: IDXGIFactory4 = unsafe { CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)) }
            .map_err(|error| backend("create D3D12 DXGI factory", error))?;
        let device = create_device(&factory, adapter)?;
        let queue_description = D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
            ..Default::default()
        };
        let chain_description = DXGI_SWAP_CHAIN_DESC1 {
            Width: size.0,
            Height: size.1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: BUFFER_COUNT as u32,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            ..Default::default()
        };
        // SAFETY: The queue description, swap-chain description and live HWND
        // are valid through the calls. D3D12 uses a direct queue as the DXGI
        // swap-chain device. All returned references are owned on this thread.
        let (queue, chain, fence) = unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&queue_description)
                .map_err(|error| backend("create direct D3D12 queue", error))?;
            let chain = factory
                .CreateSwapChainForHwnd(
                    &queue,
                    window,
                    &chain_description,
                    None,
                    None::<&IDXGIOutput>,
                )
                .map_err(|error| backend("create D3D12 swap chain", error))?;
            factory
                .MakeWindowAssociation(window, DXGI_MWA_NO_ALT_ENTER)
                .map_err(|error| backend("configure windowed D3D12 presentation", error))?;
            let fence: ID3D12Fence = device
                .CreateFence(0, D3D12_FENCE_FLAG_NONE)
                .map_err(|error| backend("create D3D12 fence", error))?;
            (queue, chain, fence)
        };
        let chain = chain
            .cast()
            .map_err(|error| backend("query flip-model D3D12 swap chain", error))?;
        let frames = create_frames(&device, &chain, layout)?;
        Ok(Self {
            frames: Some(frames),
            chain,
            queue,
            fence,
            device,
            layout,
            serial: 0,
        })
    }

    pub(crate) fn size(&self) -> (u32, u32) {
        self.layout.size
    }

    pub(crate) fn present(&mut self, pixels: &[u8]) -> Result<()> {
        // SAFETY: The swap chain is live and presentation/index lookup is
        // serialized on the window thread.
        let index = unsafe { self.chain.GetCurrentBackBufferIndex() } as usize;
        let reuse_after = self
            .frames
            .as_ref()
            .and_then(|frames| frames.get(index))
            .ok_or_else(|| {
                Error::InvalidState("D3D12 swap chain has no active back buffer".into())
            })?
            .submitted;
        self.wait(reuse_after)?;
        let serial = self.next_serial()?;
        let frame = &mut self.frames.as_mut().expect("back buffer was checked")[index];
        let commands = frame.record(self.layout, pixels)?;
        // SAFETY: The list is closed and was recorded with this same device's
        // direct allocator. The frame retains the referenced upload, target,
        // and allocator until its queue fence completes.
        unsafe { self.queue.ExecuteCommandLists(&[Some(commands)]) };
        self.serial = serial;
        frame.submitted = serial;
        // SAFETY: The command list transitions our live swap-chain target
        // back to PRESENT on its own direct queue before DXGI uses it.
        let present = unsafe { self.chain.Present(1, DXGI_PRESENT::default()) };
        // Queue the fence even when Present fails. The copy may still be in flight.
        self.signal(serial)?;
        present
            .ok()
            .map_err(|error| backend("present D3D12 swap chain", error))
    }

    pub(crate) fn resize(&mut self, size: (u32, u32)) -> Result<()> {
        if size == self.layout.size && self.frames.is_some() {
            return Ok(());
        }
        let layout = Layout::new(size)?;
        self.drain()?;
        self.frames = None;
        // SAFETY: The fence retired all copy and present work. All frame
        // allocators, lists, and back-buffer references were released above.
        unsafe {
            self.chain.ResizeBuffers(
                BUFFER_COUNT as u32,
                size.0,
                size.1,
                DXGI_FORMAT_UNKNOWN,
                DXGI_SWAP_CHAIN_FLAG::default(),
            )
        }
        .map_err(|error| backend("resize D3D12 swap chain", error))?;
        self.layout = layout;
        self.frames = Some(create_frames(&self.device, &self.chain, layout)?);
        Ok(())
    }

    pub(crate) fn drain(&mut self) -> Result<()> {
        if self.serial == 0 {
            return Ok(());
        }
        // A fresh signal covers earlier presents and copies even if one of
        // their own signals failed before it could be queued.
        let serial = self.next_serial()?;
        self.serial = serial;
        self.signal(serial)?;
        self.wait(serial)
    }

    fn next_serial(&self) -> Result<u64> {
        self.serial
            .checked_add(1)
            .filter(|value| *value != u64::MAX)
            .ok_or_else(|| Error::InvalidState("D3D12 fence value exhausted".into()))
    }

    fn signal(&self, value: u64) -> Result<()> {
        // SAFETY: This fence belongs to the queue's device. Its signal values
        // increase on the sole submitting thread.
        unsafe { self.queue.Signal(&self.fence, value) }
            .map_err(|error| backend("signal D3D12 queue fence", error))
    }

    fn wait(&self, value: u64) -> Result<()> {
        if value == 0 {
            return Ok(());
        }
        let deadline = Instant::now() + FENCE_TIMEOUT;
        loop {
            // SAFETY: The owned fence remains live while the queue runs. D3D12
            // returns u64::MAX when the device is removed.
            let completed = unsafe { self.fence.GetCompletedValue() };
            if completed == u64::MAX {
                // SAFETY: Device removal status can be queried on this live COM
                // device after the GPU or its driver has disconnected.
                return unsafe { self.device.GetDeviceRemovedReason() }
                    .map_err(|error| backend("D3D12 device removed", error))
                    .and(Err(Error::Backend("D3D12 device removed".into())));
            }
            if completed >= value {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(Error::Backend("timed out waiting for D3D12 work".into()));
            }
            thread::sleep(Duration::from_millis(1));
        }
    }
}

impl Drop for Graphics {
    fn drop(&mut self) {
        if self.frames.is_some() && self.drain().is_err() {
            // SAFETY: This status call remains valid after failed submissions.
            // A removed device can no longer read frame resources.
            let active = unsafe { self.device.GetDeviceRemovedReason() }.is_ok();
            if active {
                // Keep bounded in-flight resources alive when completion or
                // device removal cannot be established at teardown.
                std::mem::forget(self.frames.take());
            }
        }
    }
}

fn create_device(factory: &IDXGIFactory4, adapter: Adapter) -> Result<ID3D12Device> {
    let mut device = None;
    // SAFETY: A null adapter selects the default hardware adapter. For WARP,
    // DXGI returns a live owned adapter. The device output slot remains valid
    // and receives a new COM reference on success.
    unsafe {
        match adapter {
            Adapter::Hardware => {
                D3D12CreateDevice(None::<&IUnknown>, D3D_FEATURE_LEVEL_11_0, &mut device)
            }
            Adapter::Warp => {
                let warp: IDXGIAdapter = factory
                    .EnumWarpAdapter()
                    .map_err(|error| backend("enumerate D3D12 WARP adapter", error))?;
                D3D12CreateDevice(&warp, D3D_FEATURE_LEVEL_11_0, &mut device)
            }
        }
    }
    .map_err(|error| {
        Error::Unsupported(format!("create feature level 11_0 D3D12 device: {error}"))
    })?;
    device.ok_or_else(|| Error::Backend("missing D3D12 device".into()))
}

#[derive(Clone, Copy)]
struct Layout {
    size: (u32, u32),
    row_bytes: u32,
    row_pitch: u32,
}

impl Layout {
    fn new(size: (u32, u32)) -> Result<Self> {
        let (width, height) = size;
        if !supported_size(width, height) {
            return Err(Error::Unsupported(format!(
                "D3D12 surface dimensions {width} × {height}"
            )));
        }
        let row_bytes = width * 4;
        Ok(Self {
            size,
            row_bytes,
            row_pitch: row_bytes.next_multiple_of(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT),
        })
    }

    fn footprint(self) -> D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
        D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: 0,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Width: self.size.0,
                Height: self.size.1,
                Depth: 1,
                RowPitch: self.row_pitch,
            },
        }
    }

    fn byte_count(self) -> usize {
        self.row_pitch as usize * self.size.1 as usize
    }
}

struct Frame {
    list: ID3D12GraphicsCommandList,
    allocator: ID3D12CommandAllocator,
    target: ID3D12Resource,
    upload: ID3D12Resource,
    submitted: u64,
}

fn create_frames(
    device: &ID3D12Device,
    chain: &IDXGISwapChain3,
    layout: Layout,
) -> Result<[Frame; BUFFER_COUNT]> {
    Ok([
        Frame::new(device, chain, layout, 0)?,
        Frame::new(device, chain, layout, 1)?,
    ])
}

impl Frame {
    fn new(
        device: &ID3D12Device,
        chain: &IDXGISwapChain3,
        layout: Layout,
        index: u32,
    ) -> Result<Self> {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_UPLOAD,
            CreationNodeMask: 1,
            VisibleNodeMask: 1,
            ..Default::default()
        };
        let description = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: layout.byte_count() as u64,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut upload = None;
        // SAFETY: The frame index is within the live swap chain. All objects
        // are created on the same live D3D12 device. The upload heap requires
        // generic-read state and a row-major buffer. Descriptor and output
        // storage live throughout each call.
        let (target, allocator, list) = unsafe {
            let target: ID3D12Resource = chain
                .GetBuffer(index)
                .map_err(|error| backend("get D3D12 back buffer", error))?;
            let allocator: ID3D12CommandAllocator = device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .map_err(|error| backend("allocate D3D12 frame commands", error))?;
            let list: ID3D12GraphicsCommandList = device
                .CreateCommandList(
                    0,
                    D3D12_COMMAND_LIST_TYPE_DIRECT,
                    &allocator,
                    None::<&ID3D12PipelineState>,
                )
                .map_err(|error| backend("create D3D12 frame command list", error))?;
            list.Close()
                .map_err(|error| backend("close initial D3D12 command list", error))?;
            device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &description,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                    None,
                    &mut upload,
                )
                .map_err(|error| backend("create D3D12 upload buffer", error))?;
            (target, allocator, list)
        };
        let upload = upload.ok_or_else(|| Error::Backend("missing D3D12 upload buffer".into()))?;
        Ok(Self {
            list,
            allocator,
            target,
            upload,
            submitted: 0,
        })
    }

    fn record(&self, layout: Layout, pixels: &[u8]) -> Result<ID3D12CommandList> {
        self.upload(layout, pixels)?;
        // SAFETY: The frame fence has retired any previous use of this frame's
        // allocator and list. Both objects use the device's direct queue type.
        unsafe {
            self.allocator
                .Reset()
                .map_err(|error| backend("reset D3D12 frame allocator", error))?;
            self.list
                .Reset(&self.allocator, None::<&ID3D12PipelineState>)
                .map_err(|error| backend("reset D3D12 frame command list", error))?;
        }
        let destination = D3D12_TEXTURE_COPY_LOCATION {
            pResource: ManuallyDrop::new(Some(self.target.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: 0,
            },
        };
        let source = D3D12_TEXTURE_COPY_LOCATION {
            pResource: ManuallyDrop::new(Some(self.upload.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: layout.footprint(),
            },
        };
        self.transition(D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_COPY_DEST);
        // SAFETY: The source footprint is aligned, bounded by the upload
        // allocation, and matches the destination's BGRA8 size. Both resources
        // belong to this list's device and the target is in COPY_DEST state.
        unsafe {
            self.list
                .CopyTextureRegion(&destination, 0, 0, 0, &source, None)
        };
        drop(ManuallyDrop::into_inner(source.pResource));
        drop(ManuallyDrop::into_inner(destination.pResource));
        self.transition(D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_PRESENT);
        // SAFETY: These commands are recorded in the open list and the frame
        // keeps all referenced resources alive until the fence completes.
        unsafe { self.list.Close() }
            .map_err(|error| backend("close D3D12 frame command list", error))?;
        Ok(self.list.clone().into())
    }

    fn transition(&self, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) {
        let mut barrier = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: ManuallyDrop::new(Some(self.target.clone())),
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: before,
                    StateAfter: after,
                }),
            },
        };
        // SAFETY: The barrier records a transition for the frame's live target
        // on its open list. The active union field holds the cloned resource
        // reference, which is released once the call consumes the descriptor.
        unsafe {
            self.list.ResourceBarrier(std::slice::from_ref(&barrier));
            let transition = &mut *barrier.Anonymous.Transition;
            ManuallyDrop::drop(&mut transition.pResource);
        }
    }

    fn upload(&self, layout: Layout, pixels: &[u8]) -> Result<()> {
        let row_bytes = layout.row_bytes as usize;
        let height = layout.size.1 as usize;
        if pixels.len() != row_bytes * height {
            return Err(Error::InvalidData(
                "incorrect D3D12 BGRA upload extent".into(),
            ));
        }
        let read = D3D12_RANGE { Begin: 0, End: 0 };
        let written = D3D12_RANGE {
            Begin: 0,
            End: layout.byte_count(),
        };
        let mut address = std::ptr::null_mut();
        // SAFETY: This upload buffer has retired from earlier work. Map returns
        // CPU-writable storage for its only subresource. Each tightly packed
        // row fits inside the corresponding pitched upload row, and rows lie
        // within the allocation. The pointer stays local to the mapping.
        unsafe {
            self.upload
                .Map(0, Some(&read), Some(&mut address))
                .map_err(|error| backend("map D3D12 upload buffer", error))?;
            if address.is_null() {
                self.upload.Unmap(0, Some(&read));
                return Err(Error::Backend("D3D12 upload mapping returned null".into()));
            }
            for (row, input) in pixels.chunks_exact(row_bytes).enumerate() {
                let output = address.cast::<u8>().add(row * layout.row_pitch as usize);
                std::ptr::copy_nonoverlapping(input.as_ptr(), output, row_bytes);
            }
            self.upload.Unmap(0, Some(&written));
        }
        Ok(())
    }
}
