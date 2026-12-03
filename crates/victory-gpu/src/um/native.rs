//! Native Windows fallback for NVIDIA: title memory remains pagefile-backed
//! host memory, with section views providing the console's alias semantics.
//! D3D12 opens those same addresses as custom heaps and reads/writes them
//! directly; this is not local VRAM and will be slower than the RADV/NVIDIA
//! alias-memory path on Linux.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::{ID3D12Heap, ID3D12Resource};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_ALL_ACCESS, MEM_COMMIT, MEM_PRESERVE_PLACEHOLDER,
    MEM_REPLACE_PLACEHOLDER, MEM_RESERVE, MEMORY_BASIC_INFORMATION,
    MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, MapViewOfFile3, PAGE_READWRITE,
    VirtualQuery, UnmapViewOfFile, UnmapViewOfFile2,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use crate::inplace;

struct Pool {
    mapping: HANDLE,
    window: usize,
    bytes: usize,
    backing_bytes: usize,
    views: usize,
    dead: bool,
    // One D3D12 buffer over the pool's canonical backing. Every title alias
    // resolves to this resource plus its physical-page offset.
    heap: Option<ID3D12Heap>,
    buffer: Option<ID3D12Resource>,
    gpu: u64,
}

// SAFETY: handles and mapped section views remain valid until the pool's last
// alias has been unmapped; access to the pool table is under `State::pools`.
unsafe impl Send for Pool {}

struct State {
    pools: Vec<Option<Pool>>,
    views: BTreeMap<usize, (usize, usize, u64, bool)>, // base -> (bytes, pool, offset, section-map)
}

// SAFETY: state is always accessed under its mutex; D3D12 device objects are
// free-threaded and the Win32 handles are process-wide references.
unsafe impl Send for State {}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();
static ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn state() -> &'static Mutex<State> {
    STATE.get_or_init(|| {
        Mutex::new(State {
            pools: Vec::new(),
            views: BTreeMap::new(),
        })
    })
}

fn open_backing(
    device: &windows::Win32::Graphics::Direct3D12::ID3D12Device,
    address: usize,
    bytes: usize,
) -> windows::core::Result<(ID3D12Heap, ID3D12Resource, u64)> {
    let heap = inplace::open(device, address, bytes)?;
    let buffer = inplace::place(device, &heap, 0, bytes as u64)?;
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    crate::host::name(&buffer, || format!("native title backing {address:#x}+{bytes:#x}"));
    Ok((heap, buffer, gpu))
}

/// Enable only after the selected D3D12 device proves it can wrap committed
/// host memory in a placed buffer. NVIDIA's Vulkan driver is not involved.
pub(crate) fn enable() -> bool {
    if ACTIVE.load(std::sync::atomic::Ordering::Acquire) {
        return true;
    }
    // This backend is still a prototype: the capability probe does not prove
    // that sparse title ranges can be represented by the D3D12 mirrors. Keep
    // it opt-in so normal runs fail closed instead of reporting GPU-visible
    // memory based only on the small disposable probe.
    if std::env::var_os("VICTORY_EXPERIMENTAL_NATIVE_UM").as_deref()
        != Some(std::ffi::OsStr::new("1"))
    {
        return false;
    }
    let Some(host) = crate::host::host() else {
        return false;
    };
    if !host.nvidia() {
        return false;
    }
    let mut heap = None;
    let mut buffer = None;
    // A disposable 64 KiB committed allocation exercises precisely the
    // Windows path used by `inplace::open` and `inplace::place`.
    let bytes = 64 * 1024usize;
    let base = unsafe {
        windows_sys::Win32::System::Memory::VirtualAlloc(
            std::ptr::null_mut(),
            bytes,
            MEM_RESERVE | MEM_COMMIT,
            PAGE_READWRITE,
        )
    };
    if base.is_null() {
        return false;
    }
    let result = (|| -> windows::core::Result<()> {
        heap = Some(inplace::open(&host.device, base as usize, bytes)?);
        buffer = Some(inplace::place(
            &host.device,
            heap.as_ref().unwrap(),
            0,
            bytes as u64,
        )?);
        Ok(())
    })();
    drop(buffer);
    drop(heap);
    unsafe {
        windows_sys::Win32::System::Memory::VirtualFree(
            base,
            0,
            windows_sys::Win32::System::Memory::MEM_RELEASE,
        );
    }
    if let Err(error) = result {
        tracing::warn!(%error, "native D3D12 private-memory alias probe failed");
        return false;
    }
    // Physical-page aliases use pagefile sections rather than private
    // VirtualAlloc memory. Require the same D3D12 path to work for them too.
    let bytes = 64 * 1024u64;
    let mapping = unsafe {
        CreateFileMappingW(
            -1isize as HANDLE,
            std::ptr::null(),
            PAGE_READWRITE,
            (bytes >> 32) as u32,
            bytes as u32,
            std::ptr::null(),
        )
    };
    if mapping.is_null() {
        return false;
    }
    let view = unsafe { MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0, bytes as usize) };
    let address = view.Value as usize;
    let section_probe = if address == 0 {
        false
    } else {
        let heap = inplace::open(&host.device, address, bytes as usize);
        match heap {
            Ok(heap) => inplace::place(&host.device, &heap, 0, bytes)
                .map(|resource| {
                    drop(resource);
                    true
                })
                .unwrap_or(false),
            Err(error) => {
                tracing::warn!(%error, "native D3D12 pagefile-section alias probe failed");
                false
            }
        }
    };
    if address != 0 {
        unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: address as *mut c_void,
            });
        }
    }
    unsafe { windows_sys::Win32::Foundation::CloseHandle(mapping) };
    if !section_probe {
        return false;
    }
    ACTIVE.store(true, std::sync::atomic::Ordering::Release);
    tracing::warn!(
        "native Windows NVIDIA memory mode enabled: D3D12 directly aliases pagefile-backed host memory; performance is limited by PCIe/system-memory bandwidth, not RTX 4070 Ti local VRAM"
    );
    true
}

pub(crate) fn active() -> bool {
    ACTIVE.load(std::sync::atomic::Ordering::Acquire)
}

/// Make a physical-page section. Non-paged XMem allocations keep their own
/// committed address and need no second backing store.
pub(crate) fn pool(bytes: u64, combined: bool, paged: bool) -> Option<(u32, usize)> {
    if !active() || bytes == 0 || bytes > usize::MAX as u64 {
        return None;
    }
    let bytes = usize::try_from(bytes).ok()?;
    // The existing XMem path uses `(combined, paged) = (true, true)` for
    // committed write-combined allocations; those are already backed by the
    // title's private VirtualAlloc and must not allocate a duplicate section.
    let section_backed = paged && !combined;
    let (mapping, window) = if section_backed {
        let mapping = unsafe {
            CreateFileMappingW(
                -1isize as HANDLE,
                std::ptr::null(),
                PAGE_READWRITE,
                (bytes as u64 >> 32) as u32,
                bytes as u32,
                std::ptr::null(),
            )
        };
        if mapping.is_null() {
            tracing::warn!(bytes, error = %std::io::Error::last_os_error(), "native memory section creation failed");
            return None;
        }
        let view = unsafe { MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0, bytes) };
        if view.Value.is_null() {
            unsafe { windows_sys::Win32::Foundation::CloseHandle(mapping) };
            tracing::warn!(bytes, error = %std::io::Error::last_os_error(), "native memory section mapping failed");
            return None;
        }
        (mapping, view.Value as usize)
    } else {
        (std::ptr::null_mut(), 0)
    };
    let backing = if window != 0 {
        let result = crate::host::host()
            .ok_or_else(windows::core::Error::empty)
            .and_then(|host| open_backing(&host.device, window, bytes));
        match result {
            Ok((heap, buffer, gpu)) => (Some(heap), Some(buffer), gpu),
            Err(error) => {
                close_pool(Pool {
                    mapping,
                    window,
                    bytes,
                    backing_bytes: bytes,
                    views: 0,
                    dead: true,
                    heap: None,
                    buffer: None,
                    gpu: 0,
                });
                tracing::warn!(%error, bytes, "native D3D12 section pool could not be exposed as a buffer");
                return None;
            }
        }
    } else {
        (None, None, 0)
    };
    let mut state = state().lock().unwrap_or_else(|e| e.into_inner());
    // Keep IDs monotonic: pool shutdown releases the mutex before clearing
    // lazy-page bookkeeping, so reusing a just-freed slot here could clear a
    // newly-opened pool's tracking state on another thread.
    let slot = state.pools.len();
    let Some(id) = u32::try_from(slot).ok().filter(|id| (*id as usize) < 1 << 16) else {
        drop(state);
        close_pool(Pool {
            mapping,
            window,
            bytes,
            backing_bytes: bytes,
            views: 0,
            dead: true,
            heap: None,
            buffer: None,
            gpu: 0,
        });
        return None;
    };
    let pool = Some(Pool {
        mapping,
        window,
        bytes,
        backing_bytes: bytes,
        views: 0,
        dead: false,
        heap: backing.0,
        buffer: backing.1,
        gpu: backing.2,
    });
    if slot == state.pools.len() {
        state.pools.push(pool);
    } else {
        state.pools[slot] = pool;
    }
    drop(state);
    super::lazy::pool_opened(id as usize, window, bytes as u64);
    Some((id, window))
}

pub(crate) fn pool_to_card(_: u32) -> Option<usize> {
    None
}

pub(crate) fn pool_gone(id: u32) {
    let mut state = state().lock().unwrap_or_else(|e| e.into_inner());
    let close = {
        let Some(Some(pool)) = state.pools.get_mut(id as usize) else {
            return;
        };
        pool.dead = true;
        pool.views == 0
    };
    if close {
        let pool = state.pools[id as usize].take().unwrap();
        drop(state);
        let _closed = super::lazy::pool_closing(id as usize);
        close_pool(pool);
    }
}

fn close_pool(pool: Pool) {
    // D3D12 opened heaps pin the address range; release both before unmapping
    // or closing the section that supplies it.
    drop(pool.buffer);
    drop(pool.heap);
    if pool.window != 0 {
        unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: pool.window as *mut c_void,
            });
        }
    }
    if !pool.mapping.is_null() {
        unsafe { windows_sys::Win32::Foundation::CloseHandle(pool.mapping) };
    }
}

/// Map a physical section into a reserved placeholder. Committed private
/// XMem allocations are already their own canonical host backing, so those
/// alias requests are recorded as covered without replacing the allocation.
pub(crate) fn map(id: u32, offset: u64, len: usize, at: usize) -> bool {
    if !active() || len == 0 {
        return false;
    }
    let mut state = state().lock().unwrap_or_else(|e| e.into_inner());
    if state.views.contains_key(&at) {
        return false;
    }
    let Some(Some(pool)) = state.pools.get_mut(id as usize) else {
        return false;
    };
    let Some(end) = usize::try_from(offset).ok().and_then(|o| o.checked_add(len)) else {
        return false;
    };
    if end > pool.bytes {
        return false;
    }
    let mut info = MEMORY_BASIC_INFORMATION::default();
    let queried = unsafe {
        VirtualQuery(
            at as *const c_void,
            &mut info,
            std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
        )
    };
    if queried == 0 {
        return false;
    }
    let section_backed = if info.State == MEM_RESERVE {
        if pool.mapping.is_null() {
            return false;
        }
        let mapped = unsafe {
            MapViewOfFile3(
                pool.mapping,
                GetCurrentProcess(),
                at as *const c_void,
                offset,
                len,
                MEM_REPLACE_PLACEHOLDER,
                PAGE_READWRITE,
                std::ptr::null_mut(),
                0,
            )
        };
        if mapped.Value as usize != at {
            if !mapped.Value.is_null() {
                let wrong = windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: mapped.Value,
                };
                unsafe {
                    UnmapViewOfFile2(GetCurrentProcess(), wrong, MEM_PRESERVE_PLACEHOLDER);
                }
            }
            return false;
        }
        true
    } else if info.State == MEM_COMMIT {
        if !pool.mapping.is_null() {
            return false;
        }
        let region_end = (info.BaseAddress as usize).checked_add(info.RegionSize);
        if !region_end.is_some_and(|end| at.checked_add(len).is_some_and(|want| want <= end)) {
            return false;
        }
        false
    } else {
        return false;
    };
    if !section_backed && pool.buffer.is_none() {
        let Some(host) = crate::host::host() else {
            return false;
        };
        match open_backing(&host.device, at, len) {
            Ok((heap, buffer, gpu)) => {
                pool.heap = Some(heap);
                pool.buffer = Some(buffer);
                pool.backing_bytes = len;
                pool.gpu = gpu;
            }
            Err(error) => {
                tracing::warn!(%error, at = format_args!("{at:#x}"), len, "native D3D12 private XMem range could not be exposed as a buffer");
                return false;
            }
        }
    }
    pool.views += 1;
    state
        .views
        .insert(at, (len, id as usize, offset, section_backed));
    crate::um::native_mark(at, len, true);
    true
}

pub(crate) fn unmap(at: usize, len: usize) -> bool {
    if !active() {
        return false;
    }
    let mut state = state().lock().unwrap_or_else(|e| e.into_inner());
    let Some(&(bytes, id, _, section_backed)) = state.views.get(&at) else {
        // Direct aliases over committed private memory do not own the view.
        crate::um::native_mark(at, len, false);
        return true;
    };
    if bytes != len {
        return false;
    }
    // Drop any placed texture/buffer views before the title changes this
    // address; private allocations otherwise stay pinned by their heap.
    inplace::title_memory_freeing(at, len);
    if section_backed {
        let view = windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS {
            Value: at as *mut c_void,
        };
        let unmapped = unsafe {
            UnmapViewOfFile2(GetCurrentProcess(), view, MEM_PRESERVE_PLACEHOLDER)
        } != 0;
        if !unmapped {
            return false;
        }
    }
    state.views.remove(&at);
    let close = {
        let pool = state.pools[id].as_mut().unwrap();
        pool.views -= 1;
        pool.dead && pool.views == 0
    };
    crate::um::native_mark(at, len, false);
    if close {
        let pool = state.pools[id].take().unwrap();
        drop(state);
        let _closed = super::lazy::pool_closing(id);
        close_pool(pool);
    }
    true
}

/// Resolve a title range through its active physical-page aliases. Unlike the
/// old chunk mirror, the D3D12 buffer is opened on the actual section/private
/// backing, so several title addresses may resolve to the same GPU bytes.
fn resolve_range(
    views: &BTreeMap<usize, (usize, usize, u64, bool)>,
    at: usize,
    len: usize,
) -> Option<(usize, u64)> {
    if len == 0 {
        return None;
    }
    let end = at.checked_add(len)?;
    let (&base, &(bytes, id, offset, _)) = views.range(..=at).next_back()?;
    if at < base || at >= base.checked_add(bytes)? {
        return None;
    }
    let mut view_base = base;
    let mut view_bytes = bytes;
    let mut cursor = at;
    let physical = offset.checked_add((at - base) as u64)?;
    let mut expected_offset = physical;
    while cursor < end {
        let view_end = view_base.checked_add(view_bytes)?;
        if cursor < view_end {
            let advance = (end.min(view_end) - cursor) as u64;
            expected_offset = expected_offset.checked_add(advance)?;
            cursor += advance as usize;
        }
        if cursor == end {
            break;
        }
        let (&next_base, &(next_bytes, next_id, next_offset, _)) =
            views.get_key_value(&cursor)?;
        if next_base != cursor || next_id != id || next_offset != expected_offset {
            return None;
        }
        view_base = next_base;
        view_bytes = next_bytes;
    }
    Some((id, physical))
}

pub(crate) fn resolve(
    at: usize,
    len: usize,
) -> Option<(ID3D12Heap, ID3D12Resource, u64, u64)> {
    let state = state().lock().unwrap_or_else(|e| e.into_inner());
    let (id, physical) = resolve_range(&state.views, at, len)?;
    let pool = state.pools.get(id)?.as_ref()?;
    if physical > pool.backing_bytes as u64
        || len as u64 > pool.backing_bytes as u64 - physical
    {
        return None;
    }
    Some((
        pool.heap.as_ref()?.clone(),
        pool.buffer.as_ref()?.clone(),
        pool.gpu.checked_add(physical)?,
        physical,
    ))
}

pub(crate) fn gpu_at(at: usize, len: usize) -> Option<u64> {
    resolve(at, len).map(|(_, _, gpu, _)| gpu)
}

pub(crate) fn mirror_at(at: usize, len: usize) -> Option<(ID3D12Resource, u64)> {
    resolve(at, len).map(|(_, buffer, _, offset)| (buffer, offset))
}

pub(crate) fn place_for(
    at: usize,
    len: usize,
    window: bool,
) -> Option<crate::inplace::Placed> {
    let (heap, buffer, gpu, bias) = resolve(at, len)?;
    crate::inplace::counted(window, len as u64);
    Some(crate::inplace::Placed {
        buffer,
        heap,
        gpu,
        bias,
    })
}

// The records fast path expects one resource per fixed title-address chunk.
// Native pool resources are keyed by physical backing and cannot honestly be
// represented by that table, so leave it on its existing non-UM fallback.
pub(crate) fn mirrors() -> Vec<(usize, ID3D12Resource, u64)> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adjacent_alias_views_resolve_only_when_backing_offsets_continue() {
        let mut views = BTreeMap::new();
        views.insert(0x1_0000, (0x1_0000, 7, 0, true));
        views.insert(0x2_0000, (0x1_0000, 7, 0x1_0000, true));
        assert_eq!(resolve_range(&views, 0x1_8000, 0x1_8000), Some((7, 0x8000)));

        views.insert(0x3_1000, (0xf000, 7, 0x2_0000, true));
        assert_eq!(resolve_range(&views, 0x2_0000, 0x2_0000), None);
        views.insert(0x3_0000, (0x1_0000, 8, 0x2_0000, true));
        assert_eq!(resolve_range(&views, 0x2_0000, 0x2_0000), None);
        assert_eq!(resolve_range(&views, 0x1_0000, 0), None);
    }

    #[test]
    #[ignore = "requires Windows D3D12 NVIDIA hardware"]
    fn d3d12_can_open_pagefile_memory() {
        assert!(enable());
        let (id, base) = pool(64 * 1024, false, true).unwrap();
        assert_ne!(base, 0);
        pool_gone(id);
    }
}
