//! Windows DirectShow camera enumeration and capture fallback.
//!
//! Media Foundation (`MFEnumDeviceSources`) does not expose DirectShow-only
//! virtual cameras such as NVIDIA Broadcast. This module lists DirectShow video
//! capture sources without instantiating them, and captures frames through an
//! in-process DirectShow sink filter (no dependency on legacy `qedit.dll`).

use std::ffi::c_void;
use std::mem::{ManuallyDrop, size_of};
use std::ptr::{copy_nonoverlapping, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    E_FAIL, E_INVALIDARG, E_NOTIMPL, E_OUTOFMEMORY, E_POINTER, RPC_E_CHANGED_MODE, S_FALSE, S_OK,
};
use windows::Win32::Media::DirectShow::{
    ALLOCATOR_PROPERTIES, AMPROPERTY_PIN_CATEGORY, FILTER_INFO, FILTER_STATE, IAMStreamConfig,
    IBaseFilter, IBaseFilter_Impl, ICreateDevEnum, IEnumMediaTypes, IEnumMediaTypes_Impl,
    IEnumPins, IEnumPins_Impl, IFilterGraph, IGraphBuilder, IMediaControl, IMediaFilter_Impl,
    IMediaSample, IMemAllocator, IMemInputPin, IMemInputPin_Impl, IPin, IPin_Impl, PIN_DIRECTION,
    PIN_INFO, PINDIR_INPUT, PINDIR_OUTPUT, State_Paused, State_Running, State_Stopped,
    VFW_E_ALREADY_CONNECTED, VFW_E_NO_ALLOCATOR, VFW_E_NO_CLOCK, VFW_E_NOT_CONNECTED,
    VFW_E_NOT_FOUND, VFW_E_NOT_STOPPED, VFW_E_TYPE_NOT_ACCEPTED,
};
use windows::Win32::Media::IReferenceClock;
use windows::Win32::Media::KernelStreaming::IKsPropertySet;
use windows::Win32::Media::MediaFoundation::{
    AM_MEDIA_TYPE, AMPROPSETID_Pin, CLSID_FilterGraph, CLSID_MemoryAllocator,
    CLSID_SystemDeviceEnum, CLSID_VideoInputDeviceCategory, FORMAT_VideoInfo, FORMAT_VideoInfo2,
    MEDIASUBTYPE_ARGB32, MEDIASUBTYPE_I420, MEDIASUBTYPE_IYUV, MEDIASUBTYPE_MJPG,
    MEDIASUBTYPE_NV12, MEDIASUBTYPE_RGB24, MEDIASUBTYPE_RGB32, MEDIASUBTYPE_YUY2, MEDIATYPE_Video,
    PIN_CATEGORY_CAPTURE, PIN_CATEGORY_PREVIEW, PIN_CATEGORY_STILL, VIDEOINFOHEADER,
    VIDEOINFOHEADER2,
};
use windows::Win32::System::Com::StructuredStorage::IPropertyBag;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemAlloc,
    CoTaskMemFree, CoUninitialize, CreateBindCtx, IEnumMoniker, IMoniker, IPersist_Impl,
};
use windows::Win32::System::Variant::{VARIANT, VT_BSTR, VariantClear};
use windows::core::{BOOL, GUID, HRESULT, IUnknown, Interface, OutRef, PCWSTR, PWSTR, Ref, w};
use windows_core::implement;

use crate::camera_dshow::{
    DShowDeviceInfo, DShowPixelFormat, DShowVideoFormat, fps_from_avg_time, offered_dshow_label,
    ranked_dshow_format_indices, resolve_target_rect,
};
use crate::video_quality::VideoQuality;

const WAIT_SLICE: Duration = Duration::from_millis(50);

/// COM apartment guard. Tolerates callers that already initialised an STA
/// apartment on the current thread (`RPC_E_CHANGED_MODE`).
struct ComApartment {
    uninitialize: bool,
}

impl ComApartment {
    fn enter() -> Result<Self, String> {
        let result = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if result.is_ok() {
            Ok(Self { uninitialize: true })
        } else if result == RPC_E_CHANGED_MODE {
            Ok(Self {
                uninitialize: false,
            })
        } else {
            Err(format!("CoInitializeEx failed: {result:?}"))
        }
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.uninitialize {
            unsafe { CoUninitialize() };
        }
    }
}

/// Owned `AM_MEDIA_TYPE` that releases `pUnk` and `pbFormat` on drop.
struct OwnedMediaType(AM_MEDIA_TYPE);

// `AM_MEDIA_TYPE` is only touched under the pin mutex or on the owning COM thread.
unsafe impl Send for OwnedMediaType {}

impl OwnedMediaType {
    unsafe fn from_raw_copy(source: &AM_MEDIA_TYPE) -> windows::core::Result<Self> {
        let mut copy = AM_MEDIA_TYPE::default();
        unsafe { copy_media_type_into(source, &mut copy)? };
        Ok(Self(copy))
    }

    unsafe fn from_co_task_ptr(pointer: *mut AM_MEDIA_TYPE) -> Option<Self> {
        if pointer.is_null() {
            return None;
        }
        let value = unsafe { std::ptr::read(pointer) };
        unsafe { CoTaskMemFree(Some(pointer.cast())) };
        Some(Self(value))
    }

    fn try_clone(&self) -> windows::core::Result<Self> {
        unsafe { Self::from_raw_copy(&self.0) }
    }
}

impl Drop for OwnedMediaType {
    fn drop(&mut self) {
        unsafe { free_media_type_fields(&mut self.0) };
    }
}

unsafe fn free_media_type_fields(media_type: &mut AM_MEDIA_TYPE) {
    if !media_type.pbFormat.is_null() {
        unsafe { CoTaskMemFree(Some(media_type.pbFormat.cast())) };
        media_type.pbFormat = null_mut();
        media_type.cbFormat = 0;
    }
    let _ = unsafe { ManuallyDrop::take(&mut media_type.pUnk) };
}

unsafe fn copy_media_type_into(
    source: &AM_MEDIA_TYPE,
    destination: *mut AM_MEDIA_TYPE,
) -> windows::core::Result<()> {
    if destination.is_null() {
        return Err(E_POINTER.into());
    }
    let format_copy = if source.cbFormat > 0 && !source.pbFormat.is_null() {
        let buffer = unsafe { CoTaskMemAlloc(source.cbFormat as usize) }.cast::<u8>();
        if buffer.is_null() {
            return Err(E_OUTOFMEMORY.into());
        }
        unsafe { copy_nonoverlapping(source.pbFormat, buffer, source.cbFormat as usize) };
        buffer
    } else {
        null_mut()
    };
    let unknown: Option<IUnknown> = (*source.pUnk).clone();
    unsafe {
        destination.write(AM_MEDIA_TYPE {
            majortype: source.majortype,
            subtype: source.subtype,
            bFixedSizeSamples: source.bFixedSizeSamples,
            bTemporalCompression: source.bTemporalCompression,
            lSampleSize: source.lSampleSize,
            formattype: source.formattype,
            pUnk: ManuallyDrop::new(unknown),
            cbFormat: if format_copy.is_null() {
                0
            } else {
                source.cbFormat
            },
            pbFormat: format_copy,
        });
    }
    Ok(())
}

unsafe fn alloc_media_type_copy(
    source: &AM_MEDIA_TYPE,
) -> windows::core::Result<*mut AM_MEDIA_TYPE> {
    let pointer = unsafe { CoTaskMemAlloc(size_of::<AM_MEDIA_TYPE>()) }.cast::<AM_MEDIA_TYPE>();
    if pointer.is_null() {
        return Err(E_OUTOFMEMORY.into());
    }
    if let Err(error) = unsafe { copy_media_type_into(source, pointer) } {
        unsafe { CoTaskMemFree(Some(pointer.cast())) };
        return Err(error);
    }
    Ok(pointer)
}

fn alloc_co_task_wstr(text: &str) -> windows::core::Result<PWSTR> {
    let units: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let byte_len = units.len() * size_of::<u16>();
    let buffer = unsafe { CoTaskMemAlloc(byte_len) }.cast::<u16>();
    if buffer.is_null() {
        return Err(E_OUTOFMEMORY.into());
    }
    unsafe { copy_nonoverlapping(units.as_ptr(), buffer, units.len()) };
    Ok(PWSTR(buffer))
}

fn write_wide_fixed<const N: usize>(target: &mut [u16; N], text: &str) {
    target.fill(0);
    for (slot, unit) in target
        .iter_mut()
        .take(N.saturating_sub(1))
        .zip(text.encode_utf16())
    {
        *slot = unit;
    }
}

fn subtype_to_pixel_format(subtype: GUID) -> Option<DShowPixelFormat> {
    if subtype == MEDIASUBTYPE_I420 || subtype == MEDIASUBTYPE_IYUV {
        Some(DShowPixelFormat::I420)
    } else if subtype == MEDIASUBTYPE_NV12 {
        Some(DShowPixelFormat::Nv12)
    } else if subtype == MEDIASUBTYPE_YUY2 {
        Some(DShowPixelFormat::Yuy2)
    } else if subtype == MEDIASUBTYPE_RGB32 {
        Some(DShowPixelFormat::Rgb32)
    } else if subtype == MEDIASUBTYPE_ARGB32 {
        Some(DShowPixelFormat::Argb32)
    } else if subtype == MEDIASUBTYPE_RGB24 {
        Some(DShowPixelFormat::Rgb24)
    } else if subtype == MEDIASUBTYPE_MJPG {
        Some(DShowPixelFormat::Mjpeg)
    } else {
        None
    }
}

fn parse_media_type(media_type: &AM_MEDIA_TYPE) -> Option<DShowVideoFormat> {
    if media_type.majortype != MEDIATYPE_Video || media_type.pbFormat.is_null() {
        return None;
    }
    let pixel_format = subtype_to_pixel_format(media_type.subtype)?;
    let (avg_time, target, bitmap_info) = if media_type.formattype == FORMAT_VideoInfo
        && (media_type.cbFormat as usize) >= size_of::<VIDEOINFOHEADER>()
    {
        let header =
            unsafe { std::ptr::read_unaligned(media_type.pbFormat.cast::<VIDEOINFOHEADER>()) };
        (header.AvgTimePerFrame, header.rcTarget, header.bmiHeader)
    } else if media_type.formattype == FORMAT_VideoInfo2
        && (media_type.cbFormat as usize) >= size_of::<VIDEOINFOHEADER2>()
    {
        let header =
            unsafe { std::ptr::read_unaligned(media_type.pbFormat.cast::<VIDEOINFOHEADER2>()) };
        (header.AvgTimePerFrame, header.rcTarget, header.bmiHeader)
    } else {
        return None;
    };
    let stride_pixels = bitmap_info.biWidth.unsigned_abs();
    let buffer_height = bitmap_info.biHeight.unsigned_abs();
    let (width, height) = resolve_target_rect(
        target.left,
        target.top,
        target.right,
        target.bottom,
        stride_pixels,
        buffer_height,
    )?;
    let format = DShowVideoFormat {
        pixel_format,
        width,
        height,
        stride_pixels,
        buffer_height,
        frame_rate: fps_from_avg_time(avg_time),
        bottom_up: pixel_format.is_bottom_up(bitmap_info.biHeight),
    };
    format.is_valid_size().then_some(format)
}

fn read_bag_string(bag: &IPropertyBag, name: PCWSTR) -> Option<String> {
    unsafe {
        let mut variant = VARIANT::default();
        if bag.Read(name, &mut variant, None).is_err() {
            return None;
        }
        let value = if variant.Anonymous.Anonymous.vt == VT_BSTR {
            let bstr = &*variant.Anonymous.Anonymous.Anonymous.bstrVal;
            let text = bstr.to_string();
            (!text.trim().is_empty()).then_some(text)
        } else {
            None
        };
        let _ = VariantClear(&mut variant);
        value
    }
}

fn moniker_display_name(moniker: &IMoniker) -> Option<String> {
    unsafe {
        let bind_context = CreateBindCtx(0).ok()?;
        let pwstr = moniker.GetDisplayName(&bind_context, None).ok()?;
        if pwstr.is_null() {
            return None;
        }
        let text = pwstr.to_string().ok();
        CoTaskMemFree(Some(pwstr.0.cast()));
        text.filter(|value| !value.trim().is_empty())
    }
}

fn enumerate_monikers() -> Result<Vec<(DShowDeviceInfo, IMoniker)>, String> {
    unsafe {
        let device_enumerator: ICreateDevEnum =
            CoCreateInstance(&CLSID_SystemDeviceEnum, None, CLSCTX_INPROC_SERVER)
                .map_err(|error| format!("DirectShow device enumerator: {error}"))?;
        let mut moniker_enumerator: Option<IEnumMoniker> = None;
        device_enumerator
            .CreateClassEnumerator(&CLSID_VideoInputDeviceCategory, &mut moniker_enumerator, 0)
            .map_err(|error| format!("DirectShow CreateClassEnumerator: {error}"))?;
        let Some(moniker_enumerator) = moniker_enumerator else {
            return Ok(Vec::new());
        };
        let mut devices = Vec::new();
        loop {
            let mut slot: [Option<IMoniker>; 1] = [None];
            let mut fetched = 0u32;
            let status = moniker_enumerator.Next(&mut slot, Some(&mut fetched));
            if status.is_err() {
                return Err(format!("DirectShow IEnumMoniker::Next: {status:?}"));
            }
            if fetched == 0 {
                break;
            }
            let Some(moniker) = slot[0].take() else {
                break;
            };
            let Ok(bag) = moniker.BindToStorage::<_, _, IPropertyBag>(None, None) else {
                continue;
            };
            let Some(friendly_name) = read_bag_string(&bag, w!("FriendlyName")) else {
                continue;
            };
            let device_path = read_bag_string(&bag, w!("DevicePath"));
            // Require a moniker/path/CLSID identifier rather than synthesizing
            // a key from FriendlyName, so saved keys stay bound to one source.
            let Some(display_name) = moniker_display_name(&moniker)
                .or_else(|| device_path.clone())
                .or_else(|| read_bag_string(&bag, w!("CLSID")))
            else {
                continue;
            };
            devices.push((
                DShowDeviceInfo {
                    display_name,
                    friendly_name,
                    device_path,
                },
                moniker,
            ));
        }
        Ok(devices)
    }
}

/// Lists DirectShow video capture sources without binding or activating any filter.
pub(crate) fn try_list_dshow_devices() -> Result<Vec<DShowDeviceInfo>, String> {
    let _com = ComApartment::enter()?;
    enumerate_monikers().map(|items| items.into_iter().map(|(info, _)| info).collect())
}

pub(crate) struct DShowFrame {
    pub format: DShowVideoFormat,
    pub bytes: Vec<u8>,
}

pub(crate) enum DShowRead {
    Frame(DShowFrame, Duration),
    TimedOut,
    Stopped,
    Failed(String),
}

struct FrameSlotState {
    latest: Option<DShowFrame>,
    stream_ended: bool,
    stopped: bool,
    flushing: bool,
    flush_generation: u64,
}

struct FrameSlot {
    state: Mutex<FrameSlotState>,
    ready: Condvar,
}

impl FrameSlot {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(FrameSlotState {
                latest: None,
                stream_ended: false,
                stopped: false,
                flushing: false,
                flush_generation: 0,
            }),
            ready: Condvar::new(),
        })
    }

    /// Captures the current flush generation if the slot is accepting samples.
    fn admit_sample(&self) -> Option<u64> {
        let guard = self.state.lock().ok()?;
        if guard.stopped || guard.flushing {
            return None;
        }
        Some(guard.flush_generation)
    }

    fn push(&self, frame: DShowFrame, flush_generation: u64) {
        if let Ok(mut guard) = self.state.lock() {
            if guard.stopped || guard.flushing || guard.flush_generation != flush_generation {
                return;
            }
            guard.latest = Some(frame);
            self.ready.notify_one();
        }
    }

    fn mark_end_of_stream(&self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.stream_ended = true;
            self.ready.notify_all();
        }
    }

    fn mark_stopped(&self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.stopped = true;
            guard.latest = None;
            self.ready.notify_all();
        }
    }

    fn begin_flush(&self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.flushing = true;
            guard.flush_generation = guard.flush_generation.wrapping_add(1);
            guard.latest = None;
            guard.stream_ended = false;
            self.ready.notify_all();
        }
    }

    fn end_flush(&self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.flushing = false;
        }
    }

    fn wait_next(&self, timeout: Duration, stop: &AtomicBool) -> DShowRead {
        // Bound each wait step to `WAIT_SLICE` rather than comparing against an
        // absolute wall-clock deadline so waking from sleep does not look stalled.
        let mut waited = Duration::ZERO;
        let Ok(mut guard) = self.state.lock() else {
            return DShowRead::Failed("DirectShow frame lock poisoned".to_owned());
        };
        loop {
            if stop.load(Ordering::SeqCst) || guard.stopped {
                return DShowRead::Stopped;
            }
            if let Some(frame) = guard.latest.take() {
                return DShowRead::Frame(frame, waited);
            }
            if guard.stream_ended {
                return DShowRead::Failed("camera stream ended".to_owned());
            }
            if waited >= timeout {
                return DShowRead::TimedOut;
            }
            let step = (timeout - waited).min(WAIT_SLICE);
            let started = Instant::now();
            guard = match self.ready.wait_timeout(guard, step) {
                Ok((guard, _)) => guard,
                Err(_) => return DShowRead::Failed("DirectShow wait lock poisoned".to_owned()),
            };
            waited += started.elapsed().min(WAIT_SLICE);
        }
    }
}

struct PinConnection {
    connected_to: Option<IPin>,
    media_type: Option<OwnedMediaType>,
    format: Option<DShowVideoFormat>,
    allocator: Option<IMemAllocator>,
    owner_filter: Option<IBaseFilter>,
    preferred: Vec<OwnedMediaType>,
}

// `DirectShowCamera` and its COM objects live on the MTA camera thread; the
// upstream streaming thread only reads `format` and updates `media_type` under
// `PinConnection` mutex without calling methods on stored peer COM interfaces.
unsafe impl Send for PinConnection {}

/// Shared filter stop state so `Receive` rejects samples after `SinkFilter::Stop`
/// and `Disconnect` enforces `VFW_E_NOT_STOPPED` while paused or running.
struct SinkFlowFlags {
    stopped: AtomicBool,
}

impl SinkFlowFlags {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            stopped: AtomicBool::new(true),
        })
    }
}

fn clear_pin_connection(connection: &Mutex<PinConnection>) {
    // Move COM objects out before dropping so a re-entrant `Release()` cannot
    // deadlock on `connection`.
    let dropped = connection.lock().ok().map(|mut guard| {
        (
            guard.connected_to.take(),
            guard.allocator.take(),
            guard.owner_filter.take(),
            guard.media_type.take(),
        )
    });
    drop(dropped);
}

#[implement(IEnumPins)]
struct SinglePinEnum {
    pin: IPin,
    position: Mutex<usize>,
}

impl IEnumPins_Impl for SinglePinEnum_Impl {
    fn Next(&self, pin_count: u32, pins_out: *mut Option<IPin>, fetched_out: *mut u32) -> HRESULT {
        if pins_out.is_null() {
            return E_POINTER;
        }
        let Ok(mut position) = self.position.lock() else {
            return E_FAIL;
        };
        let fetched = if *position == 0 && pin_count > 0 {
            *position = 1;
            unsafe { pins_out.write(Some(self.pin.clone())) };
            1u32
        } else {
            0u32
        };
        if !fetched_out.is_null() {
            unsafe { fetched_out.write(fetched) };
        }
        if fetched == pin_count { S_OK } else { S_FALSE }
    }

    fn Skip(&self, pin_count: u32) -> windows::core::Result<()> {
        let mut position = self
            .position
            .lock()
            .map_err(|_| windows::core::Error::from(E_FAIL))?;
        let next = position.saturating_add(pin_count as usize);
        *position = next.min(1);
        if next <= 1 {
            Ok(())
        } else {
            Err(S_FALSE.into())
        }
    }

    fn Reset(&self) -> windows::core::Result<()> {
        let mut position = self
            .position
            .lock()
            .map_err(|_| windows::core::Error::from(E_FAIL))?;
        *position = 0;
        Ok(())
    }

    fn Clone(&self) -> windows::core::Result<IEnumPins> {
        let position = *self
            .position
            .lock()
            .map_err(|_| windows::core::Error::from(E_FAIL))?;
        Ok(SinglePinEnum {
            pin: self.pin.clone(),
            position: Mutex::new(position),
        }
        .into())
    }
}

#[implement(IEnumMediaTypes)]
struct MediaTypeListEnum {
    items: Vec<OwnedMediaType>,
    position: Mutex<usize>,
}

impl IEnumMediaTypes_Impl for MediaTypeListEnum_Impl {
    fn Next(
        &self,
        media_type_count: u32,
        media_types_out: *mut *mut AM_MEDIA_TYPE,
        fetched_out: *mut u32,
    ) -> HRESULT {
        if media_types_out.is_null() {
            return E_POINTER;
        }
        let Ok(mut position) = self.position.lock() else {
            return E_FAIL;
        };
        let available = self.items.len().saturating_sub(*position);
        let to_fetch = (media_type_count as usize).min(available);
        let mut staged: Vec<*mut AM_MEDIA_TYPE> = Vec::with_capacity(to_fetch);
        for offset in 0..to_fetch {
            match unsafe { alloc_media_type_copy(&self.items[*position + offset].0) } {
                Ok(copy) => staged.push(copy),
                Err(error) => {
                    for pointer in staged {
                        unsafe {
                            free_media_type_fields(&mut *pointer);
                            CoTaskMemFree(Some(pointer.cast()));
                        }
                    }
                    if !fetched_out.is_null() {
                        unsafe { fetched_out.write(0) };
                    }
                    return error.code();
                }
            }
        }
        let fetched = staged.len() as u32;
        for (offset, copy) in staged.into_iter().enumerate() {
            unsafe { media_types_out.add(offset).write(copy) };
        }
        *position += fetched as usize;
        if !fetched_out.is_null() {
            unsafe { fetched_out.write(fetched) };
        }
        if fetched == media_type_count {
            S_OK
        } else {
            S_FALSE
        }
    }

    fn Skip(&self, media_type_count: u32) -> windows::core::Result<()> {
        let mut position = self
            .position
            .lock()
            .map_err(|_| windows::core::Error::from(E_FAIL))?;
        let next = position.saturating_add(media_type_count as usize);
        if next <= self.items.len() {
            *position = next;
            Ok(())
        } else {
            *position = self.items.len();
            Err(S_FALSE.into())
        }
    }

    fn Reset(&self) -> windows::core::Result<()> {
        let mut position = self
            .position
            .lock()
            .map_err(|_| windows::core::Error::from(E_FAIL))?;
        *position = 0;
        Ok(())
    }

    fn Clone(&self) -> windows::core::Result<IEnumMediaTypes> {
        let position = *self
            .position
            .lock()
            .map_err(|_| windows::core::Error::from(E_FAIL))?;
        let cloned: windows::core::Result<Vec<_>> =
            self.items.iter().map(OwnedMediaType::try_clone).collect();
        Ok(MediaTypeListEnum {
            items: cloned?,
            position: Mutex::new(position),
        }
        .into())
    }
}

#[implement(IPin, IMemInputPin)]
struct SinkInputPin {
    connection: Arc<Mutex<PinConnection>>,
    frames: Arc<FrameSlot>,
    flow: Arc<SinkFlowFlags>,
}

impl SinkInputPin {
    fn deliver_sample(&self, sample: &IMediaSample) -> windows::core::Result<()> {
        if self.flow.stopped.load(Ordering::Acquire) {
            return Err(S_FALSE.into());
        }
        let Some(flush_generation) = self.frames.admit_sample() else {
            return Err(S_FALSE.into());
        };
        let mut dynamic_format = None;
        unsafe {
            if let Ok(media_type_pointer) = sample.GetMediaType() {
                if let Some(owned) = OwnedMediaType::from_co_task_ptr(media_type_pointer) {
                    let Some(parsed) = parse_media_type(&owned.0) else {
                        return Err(VFW_E_TYPE_NOT_ACCEPTED.into());
                    };
                    dynamic_format = Some((owned, parsed));
                }
            }
        }
        let (format, old_media_type) = {
            let mut guard = self
                .connection
                .lock()
                .map_err(|_| windows::core::Error::from(E_FAIL))?;
            let previous = if let Some((owned, parsed)) = dynamic_format {
                guard.format = Some(parsed);
                guard.media_type.replace(owned)
            } else {
                None
            };
            (guard.format, previous)
        };
        drop(old_media_type);
        let Some(format) = format else {
            return Ok(());
        };
        let actual_len = unsafe { sample.GetActualDataLength() };
        let capacity = unsafe { sample.GetSize() };
        if actual_len <= 0 || capacity <= 0 || actual_len > capacity {
            return Ok(());
        }
        let pointer = unsafe { sample.GetPointer()? };
        if pointer.is_null() {
            return Ok(());
        }
        let bytes = unsafe { std::slice::from_raw_parts(pointer, actual_len as usize) }.to_vec();
        self.frames
            .push(DShowFrame { format, bytes }, flush_generation);
        Ok(())
    }
}

impl IPin_Impl for SinkInputPin_Impl {
    fn Connect(
        &self,
        _preceivepin: Ref<IPin>,
        _pmt: *const AM_MEDIA_TYPE,
    ) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn ReceiveConnection(
        &self,
        connector: Ref<IPin>,
        media_type_pointer: *const AM_MEDIA_TYPE,
    ) -> windows::core::Result<()> {
        let connector = connector.ok()?;
        if media_type_pointer.is_null() {
            return Err(E_POINTER.into());
        }
        let media_type = unsafe { &*media_type_pointer };
        let Some(format) = parse_media_type(media_type) else {
            return Err(VFW_E_TYPE_NOT_ACCEPTED.into());
        };
        let owned = unsafe { OwnedMediaType::from_raw_copy(media_type)? };
        let mut guard = self
            .connection
            .lock()
            .map_err(|_| windows::core::Error::from(E_FAIL))?;
        if guard.connected_to.is_some() {
            return Err(VFW_E_ALREADY_CONNECTED.into());
        }
        guard.connected_to = Some(connector.clone());
        guard.media_type = Some(owned);
        guard.format = Some(format);
        Ok(())
    }

    fn Disconnect(&self) -> windows::core::Result<()> {
        if !self.flow.stopped.load(Ordering::Acquire) {
            return Err(VFW_E_NOT_STOPPED.into());
        }
        let dropped = {
            let mut guard = self
                .connection
                .lock()
                .map_err(|_| windows::core::Error::from(E_FAIL))?;
            (
                guard.connected_to.take(),
                guard.media_type.take(),
                guard.allocator.take(),
            )
        };
        drop(dropped);
        Ok(())
    }

    fn ConnectedTo(&self) -> windows::core::Result<IPin> {
        let guard = self
            .connection
            .lock()
            .map_err(|_| windows::core::Error::from(E_FAIL))?;
        guard
            .connected_to
            .clone()
            .ok_or_else(|| VFW_E_NOT_CONNECTED.into())
    }

    fn ConnectionMediaType(&self, media_type_out: *mut AM_MEDIA_TYPE) -> windows::core::Result<()> {
        if media_type_out.is_null() {
            return Err(E_POINTER.into());
        }
        let guard = self
            .connection
            .lock()
            .map_err(|_| windows::core::Error::from(E_FAIL))?;
        let Some(media_type) = guard.media_type.as_ref() else {
            return Err(VFW_E_NOT_CONNECTED.into());
        };
        unsafe { copy_media_type_into(&media_type.0, media_type_out) }
    }

    fn QueryPinInfo(&self, info_out: *mut PIN_INFO) -> windows::core::Result<()> {
        if info_out.is_null() {
            return Err(E_POINTER.into());
        }
        let filter = self
            .connection
            .lock()
            .map_err(|_| windows::core::Error::from(E_FAIL))?
            .owner_filter
            .clone();
        let mut info = PIN_INFO {
            pFilter: ManuallyDrop::new(filter),
            dir: PINDIR_INPUT,
            achName: [0; 128],
        };
        write_wide_fixed(&mut info.achName, "In");
        unsafe { info_out.write(info) };
        Ok(())
    }

    fn QueryDirection(&self) -> windows::core::Result<PIN_DIRECTION> {
        Ok(PINDIR_INPUT)
    }

    fn QueryId(&self) -> windows::core::Result<PWSTR> {
        alloc_co_task_wstr("In")
    }

    fn QueryAccept(&self, media_type_pointer: *const AM_MEDIA_TYPE) -> HRESULT {
        if media_type_pointer.is_null() {
            return E_POINTER;
        }
        let media_type = unsafe { &*media_type_pointer };
        if parse_media_type(media_type).is_some() {
            S_OK
        } else {
            S_FALSE
        }
    }

    fn EnumMediaTypes(&self) -> windows::core::Result<IEnumMediaTypes> {
        let guard = self
            .connection
            .lock()
            .map_err(|_| windows::core::Error::from(E_FAIL))?;
        let cloned: windows::core::Result<Vec<_>> = guard
            .preferred
            .iter()
            .map(OwnedMediaType::try_clone)
            .collect();
        Ok(MediaTypeListEnum {
            items: cloned?,
            position: Mutex::new(0),
        }
        .into())
    }

    fn QueryInternalConnections(
        &self,
        _pins: OutRef<IPin>,
        _pin_count: *mut u32,
    ) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn EndOfStream(&self) -> windows::core::Result<()> {
        self.frames.mark_end_of_stream();
        Ok(())
    }

    fn BeginFlush(&self) -> windows::core::Result<()> {
        self.frames.begin_flush();
        Ok(())
    }

    fn EndFlush(&self) -> windows::core::Result<()> {
        self.frames.end_flush();
        Ok(())
    }

    fn NewSegment(&self, _start: i64, _stop: i64, _rate: f64) -> windows::core::Result<()> {
        Ok(())
    }
}

impl IMemInputPin_Impl for SinkInputPin_Impl {
    fn GetAllocator(&self) -> windows::core::Result<IMemAllocator> {
        let mut guard = self
            .connection
            .lock()
            .map_err(|_| windows::core::Error::from(E_FAIL))?;
        if let Some(allocator) = guard.allocator.as_ref() {
            return Ok(allocator.clone());
        }
        let allocator: IMemAllocator =
            unsafe { CoCreateInstance(&CLSID_MemoryAllocator, None, CLSCTX_INPROC_SERVER) }
                .map_err(|_| windows::core::Error::from(VFW_E_NO_ALLOCATOR))?;
        guard.allocator = Some(allocator.clone());
        Ok(allocator)
    }

    fn NotifyAllocator(
        &self,
        allocator: Ref<IMemAllocator>,
        _read_only: BOOL,
    ) -> windows::core::Result<()> {
        let previous = {
            let mut guard = self
                .connection
                .lock()
                .map_err(|_| windows::core::Error::from(E_FAIL))?;
            std::mem::replace(&mut guard.allocator, allocator.cloned())
        };
        drop(previous);
        Ok(())
    }

    fn GetAllocatorRequirements(&self) -> windows::core::Result<ALLOCATOR_PROPERTIES> {
        Err(E_NOTIMPL.into())
    }

    fn Receive(&self, sample: Ref<IMediaSample>) -> windows::core::Result<()> {
        let Some(sample) = sample.as_ref() else {
            return Err(E_POINTER.into());
        };
        self.deliver_sample(sample)
    }

    fn ReceiveMultiple(
        &self,
        samples: *const Option<IMediaSample>,
        sample_count: i32,
    ) -> windows::core::Result<i32> {
        if samples.is_null() && sample_count > 0 {
            return Err(E_POINTER.into());
        }
        let mut processed = 0i32;
        for index in 0..sample_count.max(0) as usize {
            let sample = unsafe { &*samples.add(index) };
            if let Some(sample) = sample.as_ref() {
                self.deliver_sample(sample)?;
            }
            processed += 1;
        }
        Ok(processed)
    }

    fn ReceiveCanBlock(&self) -> windows::core::Result<()> {
        // S_FALSE tells DirectShow upstream filters that Receive does not block.
        Err(S_FALSE.into())
    }
}

/// Non-owning DirectShow filter graph reference: DirectShow forbids filters from
/// calling `AddRef` on the owning `IFilterGraph` inside `JoinFilterGraph`.
struct FilterMeta {
    state: FILTER_STATE,
    graph_raw: Option<usize>,
    clock: Option<IReferenceClock>,
    name: String,
}

#[implement(IBaseFilter)]
struct SinkFilter {
    pin: IPin,
    pin_connection: Arc<Mutex<PinConnection>>,
    flow: Arc<SinkFlowFlags>,
    meta: Mutex<FilterMeta>,
}

impl IPersist_Impl for SinkFilter_Impl {
    fn GetClassID(&self) -> windows::core::Result<GUID> {
        Ok(GUID::zeroed())
    }
}

impl IMediaFilter_Impl for SinkFilter_Impl {
    fn Stop(&self) -> windows::core::Result<()> {
        self.flow.stopped.store(true, Ordering::Release);
        if let Ok(mut meta) = self.meta.lock() {
            meta.state = State_Stopped;
        }
        // Decommit the pin allocator outside the lock so any upstream thread
        // blocked in IMemAllocator::GetBuffer unblocks before its own Stop().
        let allocator = self
            .pin_connection
            .lock()
            .ok()
            .and_then(|guard| guard.allocator.clone());
        if let Some(allocator) = allocator {
            let _ = unsafe { allocator.Decommit() };
        }
        Ok(())
    }

    fn Pause(&self) -> windows::core::Result<()> {
        self.flow.stopped.store(false, Ordering::Release);
        if let Ok(mut meta) = self.meta.lock() {
            meta.state = State_Paused;
        }
        Ok(())
    }

    fn Run(&self, _tstart: i64) -> windows::core::Result<()> {
        self.flow.stopped.store(false, Ordering::Release);
        if let Ok(mut meta) = self.meta.lock() {
            meta.state = State_Running;
        }
        Ok(())
    }

    fn GetState(&self, _dwmillisecstimeout: u32) -> windows::core::Result<FILTER_STATE> {
        let meta = self
            .meta
            .lock()
            .map_err(|_| windows::core::Error::from(E_FAIL))?;
        Ok(meta.state)
    }

    fn SetSyncSource(&self, clock: Ref<IReferenceClock>) -> windows::core::Result<()> {
        let previous = {
            let mut meta = self
                .meta
                .lock()
                .map_err(|_| windows::core::Error::from(E_FAIL))?;
            std::mem::replace(&mut meta.clock, clock.cloned())
        };
        drop(previous);
        Ok(())
    }

    fn GetSyncSource(&self) -> windows::core::Result<IReferenceClock> {
        let meta = self
            .meta
            .lock()
            .map_err(|_| windows::core::Error::from(E_FAIL))?;
        // windows-0.62's generated `IMediaFilter_Impl::GetSyncSource` returns a
        // non-null `IReferenceClock` (`NonNull<c_void>`), so it cannot return
        // `S_OK` with a null output pointer safely; return `VFW_E_NO_CLOCK` when
        // no clock has been assigned.
        meta.clock
            .clone()
            .ok_or_else(|| windows::core::Error::from(VFW_E_NO_CLOCK))
    }
}

impl IBaseFilter_Impl for SinkFilter_Impl {
    fn EnumPins(&self) -> windows::core::Result<IEnumPins> {
        Ok(SinglePinEnum {
            pin: self.pin.clone(),
            position: Mutex::new(0),
        }
        .into())
    }

    fn FindPin(&self, id: &PCWSTR) -> windows::core::Result<IPin> {
        if id.is_null() {
            return Err(E_INVALIDARG.into());
        }
        let requested = unsafe { id.to_string() }.unwrap_or_default();
        if requested.eq_ignore_ascii_case("In") {
            Ok(self.pin.clone())
        } else {
            Err(VFW_E_NOT_FOUND.into())
        }
    }

    fn QueryFilterInfo(&self, info_out: *mut FILTER_INFO) -> windows::core::Result<()> {
        if info_out.is_null() {
            return Err(E_POINTER.into());
        }
        let meta = self
            .meta
            .lock()
            .map_err(|_| windows::core::Error::from(E_FAIL))?;
        let graph = meta.graph_raw.and_then(|raw| unsafe {
            IFilterGraph::from_raw_borrowed(&(raw as *mut c_void)).cloned()
        });
        let mut info = FILTER_INFO {
            achName: [0; 128],
            pGraph: ManuallyDrop::new(graph),
        };
        write_wide_fixed(&mut info.achName, &meta.name);
        unsafe { info_out.write(info) };
        Ok(())
    }

    fn JoinFilterGraph(
        &self,
        graph: Ref<IFilterGraph>,
        name: &PCWSTR,
    ) -> windows::core::Result<()> {
        let detached = {
            let mut meta = self
                .meta
                .lock()
                .map_err(|_| windows::core::Error::from(E_FAIL))?;
            meta.graph_raw = graph.as_ref().map(|graph| graph.as_raw() as usize);
            meta.name = if name.is_null() {
                String::new()
            } else {
                unsafe { name.to_string() }.unwrap_or_default()
            };
            meta.graph_raw.is_none()
        };
        if detached {
            let dropped = self
                .pin_connection
                .lock()
                .ok()
                .and_then(|mut connection| connection.owner_filter.take());
            drop(dropped);
        }
        Ok(())
    }

    fn QueryVendorInfo(&self) -> windows::core::Result<PWSTR> {
        Err(E_NOTIMPL.into())
    }
}

fn pin_category(pin: &IPin) -> Option<GUID> {
    unsafe {
        let properties = pin.cast::<IKsPropertySet>().ok()?;
        let mut category = GUID::zeroed();
        let mut returned = 0u32;
        properties
            .Get(
                &AMPROPSETID_Pin,
                AMPROPERTY_PIN_CATEGORY.0 as u32,
                null_mut(),
                0,
                (&raw mut category).cast(),
                size_of::<GUID>() as u32,
                &mut returned,
            )
            .ok()?;
        (returned as usize == size_of::<GUID>()).then_some(category)
    }
}

fn pin_advertises_video(pin: &IPin) -> bool {
    unsafe {
        let Ok(media_type_enumerator) = pin.EnumMediaTypes() else {
            return false;
        };
        loop {
            let mut slot: [*mut AM_MEDIA_TYPE; 1] = [null_mut()];
            let mut fetched = 0u32;
            let status = media_type_enumerator.Next(&mut slot, Some(&mut fetched));
            if status.is_err() || fetched == 0 {
                break;
            }
            if let Some(owned) = OwnedMediaType::from_co_task_ptr(slot[0]) {
                if owned.0.majortype == MEDIATYPE_Video {
                    return true;
                }
            }
        }
        false
    }
}

struct OutputPinCandidate {
    priority: u8,
    pin: IPin,
    media_types: Vec<(OwnedMediaType, DShowVideoFormat)>,
}

/// Returns candidate video output pins ordered by preference:
/// `PIN_CATEGORY_CAPTURE` > `PIN_CATEGORY_PREVIEW` > uncategorised video pins.
/// Still-image (`PIN_CATEGORY_STILL`) and non-video (e.g. audio) pins are excluded.
fn find_video_output_pins(filter: &IBaseFilter) -> Result<Vec<OutputPinCandidate>, String> {
    unsafe {
        let pin_enumerator = filter
            .EnumPins()
            .map_err(|error| format!("DirectShow EnumPins: {error}"))?;
        let mut candidates = Vec::new();
        loop {
            let mut slot: [Option<IPin>; 1] = [None];
            let mut fetched = 0u32;
            let status = pin_enumerator.Next(&mut slot, Some(&mut fetched));
            if status.is_err() || fetched == 0 {
                break;
            }
            let Some(pin) = slot[0].take() else {
                break;
            };
            if pin.QueryDirection().ok() != Some(PINDIR_OUTPUT) {
                continue;
            }
            let category = pin_category(&pin);
            if category == Some(PIN_CATEGORY_STILL) {
                continue;
            }
            let media_types = collect_pin_media_types(&pin);
            if media_types.is_empty() && !pin_advertises_video(&pin) {
                continue;
            }
            let category_rank = match category {
                Some(guid) if guid == PIN_CATEGORY_CAPTURE => 4,
                Some(guid) if guid == PIN_CATEGORY_PREVIEW => 3,
                None => 2,
                Some(_) => 1,
            };
            let priority = category_rank * 2 + u8::from(!media_types.is_empty());
            candidates.push(OutputPinCandidate {
                priority,
                pin,
                media_types,
            });
        }
        candidates.sort_by(|left, right| right.priority.cmp(&left.priority));
        if candidates.is_empty() {
            return Err("DirectShow camera has no video output pin".to_owned());
        }
        Ok(candidates)
    }
}

fn collect_pin_media_types(pin: &IPin) -> Vec<(OwnedMediaType, DShowVideoFormat)> {
    let mut results = Vec::new();
    unsafe {
        if let Ok(config) = pin.cast::<IAMStreamConfig>() {
            let mut count = 0i32;
            let mut capabilities_size = 0i32;
            if config
                .GetNumberOfCapabilities(&mut count, &mut capabilities_size)
                .is_ok()
                && count > 0
                && capabilities_size >= 0
            {
                let mut capabilities_buffer = vec![0u8; (capabilities_size as usize).max(1)];
                for index in 0..count {
                    let mut media_type_pointer: *mut AM_MEDIA_TYPE = null_mut();
                    if config
                        .GetStreamCaps(
                            index,
                            &mut media_type_pointer,
                            capabilities_buffer.as_mut_ptr(),
                        )
                        .is_ok()
                    {
                        if let Some(owned) = OwnedMediaType::from_co_task_ptr(media_type_pointer) {
                            if let Some(parsed) = parse_media_type(&owned.0) {
                                results.push((owned, parsed));
                            }
                        }
                    }
                }
            }
        }
        if !results.is_empty() {
            return results;
        }
        // Virtual cameras such as NVIDIA Broadcast return E_NOINTERFACE for
        // IAMStreamConfig and advertise their formats via IPin::EnumMediaTypes.
        if let Ok(media_type_enumerator) = pin.EnumMediaTypes() {
            loop {
                let mut slot: [*mut AM_MEDIA_TYPE; 1] = [null_mut()];
                let mut fetched = 0u32;
                let status = media_type_enumerator.Next(&mut slot, Some(&mut fetched));
                if status.is_err() || fetched == 0 {
                    break;
                }
                if let Some(owned) = OwnedMediaType::from_co_task_ptr(slot[0]) {
                    if let Some(parsed) = parse_media_type(&owned.0) {
                        results.push((owned, parsed));
                    }
                }
            }
        }
    }
    results
}

fn find_moniker(device: &DShowDeviceInfo) -> Result<IMoniker, String> {
    let entries = enumerate_monikers()?;
    let mut by_display = entries
        .iter()
        .filter(|(info, _)| info.display_name.eq_ignore_ascii_case(&device.display_name));
    match (by_display.next(), by_display.next()) {
        (Some((_, moniker)), None) => return Ok(moniker.clone()),
        (Some(_), Some(_)) => {
            return Err("DirectShow camera identity is ambiguous".to_owned());
        }
        (None, _) => {}
    }
    if let Some(path) = device.device_path.as_deref() {
        let mut by_path = entries.iter().filter(|(info, _)| {
            info.device_path
                .as_deref()
                .is_some_and(|candidate| candidate.eq_ignore_ascii_case(path))
        });
        match (by_path.next(), by_path.next()) {
            (Some((_, moniker)), None) => return Ok(moniker.clone()),
            (Some(_), Some(_)) => {
                return Err("DirectShow camera identity is ambiguous".to_owned());
            }
            (None, _) => {}
        }
    }
    Err("DirectShow camera is no longer available".to_owned())
}

struct RunningGraph {
    frames: Arc<FrameSlot>,
    flow: Arc<SinkFlowFlags>,
    media_control: IMediaControl,
    graph: IGraphBuilder,
    sink_filter: IBaseFilter,
    sink_pin: IPin,
    pin_connection: Arc<Mutex<PinConnection>>,
    active_format: Option<DShowVideoFormat>,
}

fn try_start_pin_mode(
    source_filter: &IBaseFilter,
    output_pin: &IPin,
    explicit_mode: Option<&(OwnedMediaType, DShowVideoFormat)>,
    preferred: Vec<OwnedMediaType>,
) -> Result<RunningGraph, String> {
    let graph: IGraphBuilder =
        unsafe { CoCreateInstance(&CLSID_FilterGraph, None, CLSCTX_INPROC_SERVER) }
            .map_err(|error| format!("DirectShow FilterGraph: {error}"))?;
    let frames = FrameSlot::new();
    let flow = SinkFlowFlags::new();
    let pin_connection = Arc::new(Mutex::new(PinConnection {
        connected_to: None,
        media_type: None,
        format: None,
        allocator: None,
        owner_filter: None,
        preferred,
    }));
    let sink_pin: IPin = SinkInputPin {
        connection: pin_connection.clone(),
        frames: frames.clone(),
        flow: flow.clone(),
    }
    .into();
    let sink_filter: IBaseFilter = SinkFilter {
        pin: sink_pin.clone(),
        pin_connection: pin_connection.clone(),
        flow: flow.clone(),
        meta: Mutex::new(FilterMeta {
            state: State_Stopped,
            graph_raw: None,
            clock: None,
            name: String::new(),
        }),
    }
    .into();
    if let Ok(mut guard) = pin_connection.lock() {
        guard.owner_filter = Some(sink_filter.clone());
    }

    let setup_result = (|| -> Result<IMediaControl, String> {
        unsafe {
            graph
                .AddFilter(source_filter, w!("source"))
                .map_err(|error| format!("DirectShow AddFilter(source): {error}"))?;
            graph
                .AddFilter(&sink_filter, w!("sink"))
                .map_err(|error| format!("DirectShow AddFilter(sink): {error}"))?;

            if let Some((media_type, _)) = explicit_mode {
                if let Ok(config) = output_pin.cast::<IAMStreamConfig>() {
                    let _ = config.SetFormat(&media_type.0);
                }
                graph
                    .ConnectDirect(output_pin, &sink_pin, Some(&media_type.0))
                    .map_err(|error| format!("DirectShow connect pins: {error}"))?;
            } else {
                graph
                    .ConnectDirect(output_pin, &sink_pin, None)
                    .or_else(|_| graph.Connect(output_pin, &sink_pin))
                    .map_err(|error| format!("DirectShow connect pins: {error}"))?;
            }

            let media_control: IMediaControl = graph
                .cast()
                .map_err(|error| format!("DirectShow IMediaControl: {error}"))?;
            media_control
                .Run()
                .map_err(|error| format!("DirectShow Run: {error}"))?;
            Ok(media_control)
        }
    })();

    let media_control = match setup_result {
        Ok(control) => control,
        Err(error) => {
            frames.mark_stopped();
            unsafe {
                if let Ok(control) = graph.cast::<IMediaControl>() {
                    let _ = control.Stop();
                }
                flow.stopped.store(true, Ordering::Release);
                let _ = graph.Disconnect(output_pin);
                let _ = graph.Disconnect(&sink_pin);
                let _ = graph.RemoveFilter(&sink_filter);
                let _ = graph.RemoveFilter(source_filter);
            }
            clear_pin_connection(&pin_connection);
            return Err(error);
        }
    };

    let active_format = pin_connection
        .lock()
        .ok()
        .and_then(|guard| guard.format)
        .or_else(|| explicit_mode.map(|(_, format)| *format));

    Ok(RunningGraph {
        frames,
        flow,
        media_control,
        graph,
        sink_filter,
        sink_pin,
        pin_connection,
        active_format,
    })
}

pub(crate) struct DirectShowCamera {
    label: String,
    offered: Option<String>,
    frames: Arc<FrameSlot>,
    flow: Arc<SinkFlowFlags>,
    // Drop order: stop and release every COM object before `_com` calls CoUninitialize.
    media_control: IMediaControl,
    graph: IGraphBuilder,
    source_filter: IBaseFilter,
    output_pin: IPin,
    sink_filter: IBaseFilter,
    sink_pin: IPin,
    pin_connection: Arc<Mutex<PinConnection>>,
    _com: ComApartment,
}

impl DirectShowCamera {
    pub(crate) fn open(
        device: &DShowDeviceInfo,
        quality: VideoQuality,
        stop: &AtomicBool,
    ) -> Result<Option<Self>, String> {
        if stop.load(Ordering::SeqCst) {
            return Ok(None);
        }
        let com = ComApartment::enter()?;
        let moniker = find_moniker(device)?;
        if stop.load(Ordering::SeqCst) {
            return Ok(None);
        }
        let source_filter: IBaseFilter = unsafe { moniker.BindToObject(None, None) }
            .map_err(|error| format!("open DirectShow camera: {error}"))?;
        drop(moniker);
        let mut pin_candidates = find_video_output_pins(&source_filter)?.into_iter();

        let mut last_error = None;
        while let Some(candidate) = pin_candidates.next() {
            if stop.load(Ordering::SeqCst) {
                return Ok(None);
            }
            let parsed_formats: Vec<DShowVideoFormat> = candidate
                .media_types
                .iter()
                .map(|(_, format)| *format)
                .collect();
            let offered =
                (!parsed_formats.is_empty()).then(|| offered_dshow_label(&parsed_formats));
            let ranked = ranked_dshow_format_indices(&parsed_formats, quality);

            // Try each ranked advertised mode through graph startup (`Run`),
            // then fall back to unconstrained DirectShow negotiation on this pin
            // before moving to another pin.
            let attempts = ranked
                .iter()
                .copied()
                .map(Some)
                .chain(std::iter::once(None));
            for mode_index in attempts {
                if stop.load(Ordering::SeqCst) {
                    return Ok(None);
                }
                let (explicit_mode, preferred) = match mode_index {
                    Some(index) => (
                        Some(&candidate.media_types[index]),
                        candidate.media_types[index]
                            .0
                            .try_clone()
                            .into_iter()
                            .collect(),
                    ),
                    None => (
                        None,
                        ranked
                            .iter()
                            .filter_map(|&index| candidate.media_types[index].0.try_clone().ok())
                            .collect(),
                    ),
                };
                match try_start_pin_mode(&source_filter, &candidate.pin, explicit_mode, preferred) {
                    Ok(running) => {
                        let label = running
                            .active_format
                            .map(|format| format.label())
                            .unwrap_or_else(|| "DirectShow".to_owned());
                        // Once the camera owns the COM apartment, it can also stop here on
                        // cancellation. Release the other graph references before that can happen.
                        drop(candidate.media_types);
                        drop(pin_candidates);
                        let camera = Self {
                            label,
                            offered,
                            frames: running.frames,
                            flow: running.flow,
                            media_control: running.media_control,
                            graph: running.graph,
                            source_filter,
                            output_pin: candidate.pin,
                            sink_filter: running.sink_filter,
                            sink_pin: running.sink_pin,
                            pin_connection: running.pin_connection,
                            _com: com,
                        };
                        if stop.load(Ordering::SeqCst) {
                            drop(camera);
                            return Ok(None);
                        }
                        return Ok(Some(camera));
                    }
                    Err(error) => last_error = Some(error),
                }
            }
        }

        Err(last_error
            .unwrap_or_else(|| "DirectShow camera has no connectable video pin".to_owned()))
    }

    pub(crate) fn format_label(&self) -> String {
        self.label.clone()
    }

    pub(crate) fn offered_formats(&self) -> Option<String> {
        self.offered.clone()
    }

    pub(crate) fn read_frame(&self, timeout: Duration, stop: &AtomicBool) -> DShowRead {
        self.frames.wait_next(timeout, stop)
    }

    pub(crate) fn stop_stream(&mut self) {
        self.frames.mark_stopped();
        unsafe {
            let _ = self.media_control.Stop();
        }
        self.flow.stopped.store(true, Ordering::Release);
    }
}

impl Drop for DirectShowCamera {
    fn drop(&mut self) {
        self.stop_stream();
        unsafe {
            let _ = self.graph.Disconnect(&self.output_pin);
            let _ = self.graph.Disconnect(&self.sink_pin);
            let _ = self.graph.RemoveFilter(&self.sink_filter);
            let _ = self.graph.RemoveFilter(&self.source_filter);
        }
        clear_pin_connection(&self.pin_connection);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_frame() -> DShowFrame {
        DShowFrame {
            format: DShowVideoFormat {
                pixel_format: DShowPixelFormat::Rgb32,
                width: 4,
                height: 4,
                stride_pixels: 4,
                buffer_height: 4,
                frame_rate: 30,
                bottom_up: true,
            },
            bytes: vec![0; 64],
        }
    }

    #[test]
    fn begin_flush_discards_in_flight_samples_even_after_end_flush() {
        let slot = FrameSlot::new();
        let stop = AtomicBool::new(false);
        let pre_flush_gen = slot.admit_sample().expect("admitted before flush");
        slot.begin_flush();
        assert!(slot.admit_sample().is_none(), "rejected while flushing");
        slot.end_flush();
        // Sample admitted before BeginFlush must not enqueue after EndFlush.
        slot.push(dummy_frame(), pre_flush_gen);
        assert!(matches!(
            slot.wait_next(Duration::from_millis(10), &stop),
            DShowRead::TimedOut
        ));
        // Fresh post-flush sample is accepted.
        let post_flush_gen = slot.admit_sample().expect("admitted after end_flush");
        assert_ne!(post_flush_gen, pre_flush_gen);
        slot.push(dummy_frame(), post_flush_gen);
        assert!(matches!(
            slot.wait_next(Duration::from_millis(50), &stop),
            DShowRead::Frame(_, _)
        ));
    }
}
