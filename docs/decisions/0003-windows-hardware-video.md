# Proposed Windows hardware video path

**Status:** Implemented, with physical-adapter acceptance pending. Shared-device D3D11/NV12 presentation and CPU/WARP fallback are implemented; hardware decode-engine or Media Foundation tracing and on-device seek/resize evidence remain required.

Milestone 2 starts with one adapter and one D3D11 device per playback session. Negotiate the device and a supported decoder-output/presentation pair before starting Media Foundation decoding. Keep the existing CPU path for headless clients, WARP and configurations that cannot negotiate direct presentation.

## Decode and present

Create the D3D11 device with video support and associate it with an `IMFDXGIDeviceManager`. Pass the manager to the Media Foundation Source Reader. Probe the adapter's H.264 decoder profile and NV12 output, then validate the device and texture description of the first actual decoded GPU buffer. Expose decode mode separately from surface storage mode because a software decoder can also hand back a GPU surface.

Use the native texture and subresource to create a D3D11 video processor input view. Convert NV12 into the swap-chain render target with `VideoProcessorBlt`, specifying the stream's color matrix, range and display rectangle. Decoder-bound texture arrays have restrictions on shader-resource views. A direct path uses the decoder surface as the input view and avoids CPU upload and readback. [Media Foundation D3D11 decoding](https://learn.microsoft.com/windows/win32/medfound/supporting-direct3d-11-video-decoding-in-media-foundation) · [D3D11 bind flags](https://learn.microsoft.com/windows/win32/api/d3d11/ne-d3d11-d3d11_bind_flag) · [Video processor input views](https://learn.microsoft.com/windows/win32/api/d3d11/nf-d3d11-id3d11videodevice-createvideoprocessorinputview)

## Surface ownership

Hold the Media Foundation sample until the GPU has finished reading its texture. A COM texture reference by itself does not reserve a decoder pool slot. Keep queued and in-flight leases bounded inside the session so an application cannot retain decoder surfaces through public poll results. Carry presentation metadata through that path and use explicit detached capture where needed. Retire a lease on device completion, outside the immediate-context lock. Seek discards queued samples, retires submitted work separately and invalidates the old presentation generation. Resize follows the existing back-buffer release and reacquire rules. [Media Foundation sample ownership](https://learn.microsoft.com/windows/win32/medfound/supporting-direct3d-11-video-decoding-in-media-foundation) · [DXGI completion event](https://learn.microsoft.com/windows/win32/api/dxgi1_2/nf-dxgi1_2-idxgidevice2-enqueuesetevent)

## Evidence

Verify the decoder and renderer use the same device, the selected format and color space, lease retirement, seek and resize, and absence of CPU transfers on the direct path. Confirm hardware decode on a physical adapter using video-decode engine activity or Media Foundation tracing. WARP covers deterministic presentation and fallback. Use the pinned Makepad, wgpu and Dawn references to compare resize, buffer ownership and queue handling. The Windows SDK and Microsoft documentation define the matching API contracts. [Pinned references](../../refs/REFS.md)
