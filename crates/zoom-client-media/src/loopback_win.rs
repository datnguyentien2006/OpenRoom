//! The Windows end of system-audio sharing: WASAPI **process loopback**.
//!
//! "Share system audio" means capture what this machine is playing. The obvious
//! way to do that is render loopback — a capture stream straight off the default
//! speaker's mix — but that recaptures everything, including the very audio this
//! client is playing into the speaker, so the room hears its own output again.
//! That is echo, and no post-mic mixer can remove it once it is in the ring.
//!
//! So this backend uses **process loopback** instead: an activation of the
//! virtual "process loopback" device that reports the rendered audio of a chosen
//! process tree, activated with
//! [`PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE`] on our own PID. The
//! capture therefore contains every other application's playback and *not* the
//! meeting's, which is exactly what a screen share should carry. The
//! cross-platform ring, mixer and limiter live in [`crate::loopback`]; this file
//! is only the device seam, and everything it pushes is mono 48 kHz `f32`.
//!
//! This module is compiled only on Windows with the `audio-device` feature, so
//! it carries no internal `#[cfg]` gates. It never panics: a failure logs and
//! the thread returns, the ring underruns, and the send path renders silence.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::Duration;

use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0,
    AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS,
    ActivateAudioInterfaceAsync, IActivateAudioInterfaceAsyncOperation,
    IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl,
    IAudioCaptureClient, IAudioClient, PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
    VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
};
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
};
use windows::Win32::System::Com::{
    COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::Variant::VT_BLOB;
use windows::core::{HRESULT, IUnknown, Interface, Ref, Result as WinResult, implement};

use crate::loopback::{
    LoopbackProducer, SampleKind, WAVE_FORMAT_EXTENSIBLE, classify, downmix_to_mono, pcm16_to_f32,
};
use crate::resample::Resampler;

/// Start the capture thread and hand back its handle immediately.
///
/// Opening a device blocks, so it happens on the new thread rather than on the
/// caller's; the only error this function itself returns is a thread that could
/// not be spawned. The thread name is what a dump or profiler shows, so a hung
/// capture is identifiable at a glance.
pub(crate) fn spawn_capture(
    producer: LoopbackProducer,
    stop: Arc<AtomicBool>,
) -> Result<JoinHandle<()>, String> {
    std::thread::Builder::new()
        .name("zr-loopback-capture".into())
        .spawn(move || capture_thread(producer, stop))
        .map_err(|e| format!("could not spawn the system-audio capture thread: {e}"))
}

/// The capture thread's body: initialize COM for the thread, run the capture,
/// and report (never propagate) a failure.
fn capture_thread(mut producer: LoopbackProducer, stop: Arc<AtomicBool>) {
    // SAFETY: `CoInitializeEx` is thread setup. `S_OK` means this call owns the
    // initialization and must balance it with `CoUninitialize`; `S_FALSE` and
    // `RPC_E_CHANGED_MODE` mean COM was already up and is not ours to balance.
    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let uninit = if hr == HRESULT(0) {
        true
    } else if hr == S_FALSE || hr == RPC_E_CHANGED_MODE {
        false
    } else {
        eprintln!(
            "system-audio capture: CoInitializeEx failed: {}",
            windows::core::Error::from_hresult(hr)
        );
        return;
    };
    let _com = ComGuard { uninit };
    if let Err(e) = run_capture(&mut producer, &stop) {
        // The caller's `Loopback::start` has long since returned `Ok`; a device
        // that would not open is a warning and a silent (underrunning) ring,
        // not a crash.
        eprintln!("system-audio capture: {e}");
    }
}

/// Open the process-loopback client, configure it, and pump packets into
/// `producer` until `stop` is set or the device fails.
fn run_capture(producer: &mut LoopbackProducer, stop: &AtomicBool) -> Result<(), String> {
    let client = open_process_loopback_client(stop)?;

    // SAFETY: `client` came from a successful activation; `GetMixFormat` returns
    // a CoTaskMem-owned WAVEFORMATEX that the caller must free.
    let mix = unsafe { client.GetMixFormat() }
        .map_err(|e| format!("IAudioClient::GetMixFormat failed: {e}"))?;
    // Owns (and frees) the mix format on every return path from here on.
    let _mix = MixFormat(mix);

    // SAFETY: `mix` is the live GetMixFormat allocation. Reading fields by value
    // from a packed struct through a raw pointer is sound; the pointer is not
    // freed until `_mix` drops.
    let tag = unsafe { (*mix).wFormatTag };
    let channels = unsafe { (*mix).nChannels } as usize;
    let rate = unsafe { (*mix).nSamplesPerSec };
    let bits = unsafe { (*mix).wBitsPerSample };
    // An EXTENSIBLE mix format is really a WAVEFORMATEXTENSIBLE; SubFormat says
    // whether the samples are float or PCM.
    // SAFETY: only read when the tag says the buffer is a WAVEFORMATEXTENSIBLE,
    // which WASAPI guarantees.
    // `WAVEFORMATEXTENSIBLE` is `packed(1)`, so `SubFormat` sits at a 1-byte
    // alignment. Forming a reference to it (even inside `to_u128`) is UB and
    // rustc rejects it (E0793); read the bytes unaligned into a local instead.
    let subformat = (tag == WAVE_FORMAT_EXTENSIBLE).then(|| unsafe {
        std::ptr::addr_of!((*(mix as *const WAVEFORMATEXTENSIBLE)).SubFormat)
            .read_unaligned()
            .to_u128()
    });

    let kind = classify(tag, bits, subformat).ok_or_else(|| {
        format!("unsupported WASAPI mix format: tag {tag:#06X}, {bits} bits per sample")
    })?;
    if channels == 0 || rate == 0 {
        return Err(format!(
            "invalid WASAPI mix format: {channels} channels at {rate} Hz"
        ));
    }

    // 200 ms is long enough to ride out a scheduling hiccup and short enough
    // that the ring's own ~341 ms still bounds end-to-end latency.
    let duration = 200 * 10_000i64;
    // SAFETY: the client is freshly activated; `mix` is a valid format pointer
    // that outlives this call, and no audio-session GUID is needed.
    unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            // Process loopback is a loopback stream; the flag is correct here
            // and, per WASAPI, harmless.
            AUDCLNT_STREAMFLAGS_LOOPBACK,
            duration,
            0,
            mix as *const WAVEFORMATEX,
            None,
        )
    }
    .map_err(|e| format!("IAudioClient::Initialize failed: {e}"))?;

    // SAFETY: the capture service exists once the client is initialized.
    let capture: IAudioCaptureClient = unsafe { client.GetService::<IAudioCaptureClient>() }
        .map_err(|e| format!("IAudioClient::GetService(IAudioCaptureClient) failed: {e}"))?;

    // SAFETY: the client is initialized in shared loopback mode.
    unsafe { client.Start() }.map_err(|e| format!("IAudioClient::Start failed: {e}"))?;

    let result = capture_loop(&capture, stop, kind, channels, rate, producer);

    // Always stop the stream on the way out (stop requested or a device error);
    // a failure to stop is not actionable when we are already leaving.
    // SAFETY: the client was started above.
    unsafe {
        let _ = client.Stop();
    }
    result
}

/// The packet pump. Runs until `stop` is set (checked every iteration, including
/// between packets) or a COM call fails.
fn capture_loop(
    capture: &IAudioCaptureClient,
    stop: &AtomicBool,
    kind: SampleKind,
    channels: usize,
    rate: u32,
    producer: &mut LoopbackProducer,
) -> Result<(), String> {
    // Source frames per 48 kHz output frame. The downmix happens first, so the
    // resampler is fed mono: it is a one-channel resampler regardless of how
    // many channels the device delivered.
    let ratio = rate as f64 / 48_000.0;
    let mut resampler = Resampler::new(1);
    let mut mono: Vec<f32> = Vec::with_capacity(1024);
    let mut interleaved: Vec<f32> = Vec::new();
    let mut queue: VecDeque<f32> = VecDeque::new();
    let mut mono48: Vec<f32> = Vec::new();

    while !stop.load(Ordering::Acquire) {
        // Drain every packet the engine has ready before sleeping. A stop that
        // arrives mid-drain still exits promptly because the check is at the top
        // of the inner loop, before any buffer is acquired.
        loop {
            if stop.load(Ordering::Acquire) {
                return Ok(());
            }

            // SAFETY: COM call on a started capture client.
            let packet_frames = match unsafe { capture.GetNextPacketSize() } {
                Ok(n) => n,
                Err(e) => {
                    return Err(format!(
                        "IAudioCaptureClient::GetNextPacketSize failed: {e}"
                    ));
                }
            };
            if packet_frames == 0 {
                break;
            }

            let mut data: *mut u8 = std::ptr::null_mut();
            let mut frames: u32 = 0;
            let mut flags: u32 = 0;
            // SAFETY: the three out-pointers are valid for the duration of the
            // call; no device/QPC position is requested.
            if let Err(e) =
                unsafe { capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None) }
            {
                return Err(format!("IAudioCaptureClient::GetBuffer failed: {e}"));
            }

            // Build this packet as mono samples in `mono`.
            mono.clear();
            let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
            if silent || data.is_null() {
                // A silent packet may carry no data; feed the matching count of
                // zeros so timing stays continuous through the resampler.
                mono.resize(frames as usize, 0.0);
            } else {
                let total = frames as usize * channels;
                match kind {
                    SampleKind::F32 => {
                        // SAFETY: `data` points at `frames * channels` f32
                        // samples and is valid until ReleaseBuffer below.
                        let samples =
                            unsafe { std::slice::from_raw_parts(data as *const f32, total) };
                        downmix_to_mono(samples, channels, &mut mono);
                    }
                    SampleKind::I16 => {
                        // SAFETY: as above, interpreted as signed 16-bit PCM.
                        let samples =
                            unsafe { std::slice::from_raw_parts(data as *const i16, total) };
                        interleaved.clear();
                        interleaved.extend(samples.iter().copied().map(pcm16_to_f32));
                        downmix_to_mono(&interleaved, channels, &mut mono);
                    }
                }
            }

            // Every GetBuffer success pairs with exactly one ReleaseBuffer —
            // silent, converted, or otherwise — so the engine never leaks a
            // packet on the silent branch.
            // SAFETY: `frames` is the frame count GetBuffer reported.
            if let Err(e) = unsafe { capture.ReleaseBuffer(frames) } {
                return Err(format!("IAudioCaptureClient::ReleaseBuffer failed: {e}"));
            }

            resampler.push(&mono, ratio, 1, &mut queue);
            if !queue.is_empty() {
                mono48.clear();
                mono48.extend(queue.drain(..));
                producer.push(&mono48);
            }
        }

        // Poll cheaply rather than busy-spinning; this 10 ms wait, together
        // with the activation wait's own 100 ms slices, keeps a stop join well
        // under the 500 ms the loopback contract allows.
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

/// Activate the process-loopback client, excluding this process tree.
fn open_process_loopback_client(stop: &AtomicBool) -> Result<IAudioClient, String> {
    // Excluding our own process tree is the whole point: the meeting's playback
    // is never recaptured, so it cannot be fed back as echo.
    let params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: std::process::id(),
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
            },
        },
    };

    // A VT_BLOB PROPVARIANT whose blob points at `params`. Building the union
    // literals is safe; only the API's read of the blob is outside Rust's type
    // system. `params` outlives the call.
    let prop = PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: windows::Win32::System::Com::BLOB {
                        cbSize: std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                        pBlobData: std::ptr::addr_of!(params).cast_mut().cast::<u8>(),
                    },
                },
            }),
        },
    };

    let (tx, rx) = mpsc::channel();
    let handler: IActivateAudioInterfaceCompletionHandler = Completion { tx }.into();

    // SAFETY: the device id and IID are static; `prop` is a valid VT_BLOB
    // PROPVARIANT live across the call; `handler` outlives the wait below.
    let operation = unsafe {
        ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&prop as *const PROPVARIANT),
            &handler,
        )
    }
    .map_err(|e| format!("ActivateAudioInterfaceAsync failed: {e}"))?;

    // Activation is asynchronous: the handler signals completion from an MTA
    // thread. Wait in short slices rather than one 5 s `recv_timeout`, so a
    // `stop` requested while the device is still activating — the ordinary
    // teardown path, including `Drop for Loopback` on the send thread — returns
    // promptly instead of holding the worker for the whole timeout. 50 x 100 ms
    // keeps the overall ceiling at 5 s.
    let mut completed = false;
    for _ in 0..50 {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(()) => {
                completed = true;
                break;
            }
            Err(RecvTimeoutError::Timeout) => {
                if stop.load(Ordering::Acquire) {
                    return Err("system-audio capture stopped during activation".to_string());
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                return Err(
                    "the activation handler dropped before reporting completion".to_string()
                );
            }
        }
    }
    if !completed {
        return Err("timed out waiting for the process-loopback capture to activate".to_string());
    }

    let mut activate_result = HRESULT(0);
    let mut activated: Option<IUnknown> = None;
    // SAFETY: both out-pointers are valid and the operation has completed.
    unsafe { operation.GetActivateResult(&mut activate_result, &mut activated) }.map_err(|e| {
        format!("IActivateAudioInterfaceAsyncOperation::GetActivateResult failed: {e}")
    })?;
    activate_result
        .ok()
        .map_err(|e| format!("process-loopback activation returned an error: {e}"))?;
    let unknown =
        activated.ok_or_else(|| "process-loopback activation returned no interface".to_string())?;
    unknown
        .cast::<IAudioClient>()
        .map_err(|e| format!("activated interface is not IAudioClient: {e}"))
}

/// The `IActivateAudioInterfaceCompletionHandler` that turns the asynchronous
/// activation into a blocking wait. The MTA callback runs `send`, which is
/// internally synchronized, so no mutex is needed for the one-shot signal.
#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Completion {
    tx: mpsc::Sender<()>,
}

impl IActivateAudioInterfaceCompletionHandler_Impl for Completion_Impl {
    fn ActivateCompleted(
        &self,
        _operation: Ref<IActivateAudioInterfaceAsyncOperation>,
    ) -> WinResult<()> {
        // The result is read from the operation object we already hold; this
        // callback only has to wake the thread waiting on `rx`. A send error
        // means that thread already timed out, which is not a failure here.
        let _ = self.tx.send(());
        Ok(())
    }
}

/// Frees the `GetMixFormat` allocation on drop, so every error path below the
/// call frees it exactly once.
struct MixFormat(*mut WAVEFORMATEX);

impl Drop for MixFormat {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the pointer came from GetMixFormat's CoTaskMem allocation
            // and is freed exactly once, here.
            unsafe { CoTaskMemFree(Some(self.0 as *const c_void)) };
        }
    }
}

/// Balances a successful `CoInitializeEx` with `CoUninitialize`.
struct ComGuard {
    uninit: bool,
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.uninit {
            // SAFETY: only set when this thread's CoInitializeEx returned S_OK.
            unsafe { CoUninitialize() }
        }
    }
}

const S_FALSE: HRESULT = HRESULT(1);
const RPC_E_CHANGED_MODE: HRESULT = HRESULT(0x8001_0106u32 as i32);
