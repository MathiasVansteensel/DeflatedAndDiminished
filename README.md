# VIctory xmem — Windows + NVIDIA, with the Linux/AMD path retained

A single source tree for [VIctory](https://github.com/Marvisak/VIctory), the
Xbox Series X|S emulator. This branch combines newer upstream xmem work with
the NVIDIA fork's shader translation, pipeline scheduling, prepared-blob,
and 12 GB memory tunings. The Windows/MSVC code and NVIDIA tuning are being integrated. A native
D3D12/Win32 fallback is under development, but it is **not a validated or
usable Windows/NVIDIA backend**; see the status below. Do not use this branch
to run a game expecting GPU-visible title memory.

No game files or proprietary FidelityFX SDK files are included. Bring your
own game dump and any optional SDK files.

## Windows + NVIDIA (RTX 4070 Ti target)

**Runtime status: backend work in progress; not supported for gameplay.** The
working tree contains an uncompiled D3D12/Win32 fallback experiment for NVIDIA
using pagefile-backed sections and `ID3D12Device13::OpenExistingHeapFromAddress1`.
The native path is being changed to open each XMem section/private backing as
a D3D12 heap and resolve title aliases to that backing's GPU virtual address,
rather than opening the emulator's enormous sparse title-address reservation.
This is still an unvalidated prototype: per-pool resource creation, alias-range
resolution, texture placements, descriptor-record paths, and resource lifetime
need Windows compilation and NVIDIA hardware tests. It is disabled by default
(activation requires explicit opt-in via `VICTORY_EXPERIMENTAL_NATIVE_UM=1`);
do not enable it or use it for gameplay. It does not use the Linux NVIDIA
fork's Vulkan layer, `dma-buf`, `mremap`, or RADV-private
`VkMemoryAliasInfoRADV` interface.

D3D12 GPU upload heaps are not currently used as a substitute for unified
memory: they do not by themselves expose their backing at the emulator's
existing XMem virtual addresses, and D3D12 documents CPU-accessible heaps as
ineligible for shared-heap flags. See Microsoft's [GPU Upload Heaps
specification](https://microsoft.github.io/DirectX-Specs/d3d/D3D12GPUUploadHeaps.html)
and [Shared Heaps documentation](https://learn.microsoft.com/en-us/windows/win32/direct3d12/shared-heaps).

No Windows compilation, NVIDIA hardware test, or gameplay validation has been
performed for this work-in-progress. The successful hosted Windows CI run only
covers the configured non-GPU package tests; it is not evidence that this
fallback compiles or that Windows/NVIDIA gameplay works. Retain the AMD/Linux
path and do not treat this branch as a playable Windows/NVIDIA release until
the fallback is compiled, semantics are verified, and the target hardware is
tested.

Build from a normal, non-elevated PowerShell session on Windows 10/11.
Install Rust using rustup (the pinned version and `x86_64-pc-windows-msvc`
target are selected by `rust-toolchain.toml`), Visual Studio Build Tools with
the **Desktop development with C++** workload, and a Windows 10/11 SDK. Open
a **Developer PowerShell for VS** so `cl.exe` and `link.exe` are available.
Resizable BAR / Above 4G Decoding are useful for GPU memory paths but do not
resolve the current backend gaps. Do not launch a game on the assumption that
this experimental code is safe or playable.

```powershell
.\scripts\build.ps1
```

This build command is for compilation checks only; do not launch the produced
executable on Windows/NVIDIA while the native memory backend remains
unvalidated.

The optimized build uses `x86-64-v3` (AVX2); pass `-Portable` to
`scripts/build.ps1` for a generic x86-64 build. Use `-Build diag` on both
scripts to select the diagnostics profile. The first run may spend several
minutes translating and warming pipelines; later runs reuse the pipeline and
shader caches. `VICTORY_WARM=0` skips the upfront warm pass, trading faster
startup for missing geometry and stutter while pipelines are created on first
use. Keep the process non-elevated so the driver uses the normal per-user
shader cache.

The play script defaults are tuned for a 12 GB card: a 1,536 MiB texture
pool, 9,216 MiB VRAM budget, 10 pipeline workers, 50 ms draw waits, 100 ms
dispatch waits, a 120 s per-pipeline warm limit, and in-place BVH building.
These are starting points rather than a guarantee for every game, driver, or
background workload; override with `-More` or disable the builder with
`-NoRayTracing`. The Windows/NVIDIA integration has not yet been benchmarked
on an RTX 4070 Ti in this workspace, so no Windows frame-rate claim is made.
The two NVIDIA decal-defragmenter shaders are left out by
default because they spend frame time without useful host work. Set
`VICTORY_LEAVE_OUT` to a comma-separated list of 16-digit shader hashes to
replace that default, or set it to `0` to leave nothing out.

| Setting | Windows/NVIDIA default | Effect |
|---------|------------------------|--------|
| `VICTORY_TEXTURE_POOL_MB` | `1536` | Upper bound for pooled textures; zero means unlimited. Beyond the cap, textures use individual allocations so empty pool blocks can return. |
| `VICTORY_VRAM_BUDGET_MB` | `9216` | Budget-led choices use this card-memory budget instead of the system-reported one. |
| `VICTORY_UM_CARD_KEEP_MB` | half of BAR-visible VRAM | Amount held back for the host; unset uses half the reachable card memory on NVIDIA. |
| `VICTORY_PIPELINE_WORKERS` | `10` | Pipeline compiler workers, clamped to 1–16; quick requested pipelines retain workers ahead of known-slow compiles. |
| `VICTORY_DRAW_WAIT_MS` / `VICTORY_DISPATCH_WAIT_MS` | `50` / `100` | Per-frame wait budgets; NVIDIA compiles many pipelines slowly, so draws/dispatches continue without them rather than stalling the frame. |
| `VICTORY_WARM_LONGEST_S` | `120` | Timeout for one pipeline during warm-up; extend for very slow ray-traced shadow shaders. |
| `VICTORY_LEAVE_OUT` | two NVIDIA hashes | Comma-separated shader hashes omitted each frame; set to `0` to disable the default list. |
| `VICTORY_PAIR_MEET` | enabled | Pair-meeting fallback for wave64 shaders on 32-lane GPUs; setting `0` requires clearing the shader translation cache. |
| `VICTORY_BVH_BUILDER` / `VICTORY_BVH_IN_PLACE` | `1` / `1` | Enables the title's BVH builder and places its memory in title addresses where possible. |
| `VICTORY_DXIL` / `VICTORY_DXC` | newest Windows SDK tools when found | Optional DXIL validator DLL and compiler executable. |
| `VICTORY_FIDELITYFX_DIR` | unset | Folder containing the user-supplied FidelityFX upscaler DLL for `VICTORY_FSR_4K`. |

Caches and user configuration remain local; do not add game files, SDK DLLs,
or generated caches to Git. The NVIDIA-specific Vulkan layer and Wine/Mesa
patches from the Linux fork are not used by this native Windows build.

## Linux + AMD status (upstream reference)

[VIctory](https://github.com/Marvisak/VIctory) on Linux with an AMD card.
A patched RADV maps the title's memory straight into the GPU, the way the
console shares it, so nothing is copied back and forth every frame.

## Status (2026-11-27)

About 44 fps at 1080p (Series X profile, ray tracing off) on the one machine
tested: Ryzen 9 5950X, 32 GB, RX 9070 XT, Arch, Wine 11.22.

## Linux/AMD run

```sh
./setup.sh
echo 'GAME=/path/to/your/dump' > run.conf
./run.sh shaders
./run.sh play
```

`setup.sh` fetches and builds Mesa, vkd3d-proton, a wineserver for your Wine,
the Windows SDK and VIctory itself. It names any tool it misses.
Saves, caches and logs stay in `local/`.

The first `play` prepares every pipeline from your dump before the game opens:
several minutes and about 6 GiB of cache. If you interrupt it, run `play` again
and it resumes. With `VICTORY_WARM=0` the game opens at once
instead and each pipeline is made the first time it is drawn: missing
geometry and stutter at first, less each run as the cache fills.

Settings go after the mode, or in `run.conf`:

| Setting | Effect |
|---------|--------|
| `CONSOLE=series-s` | Series S profile |
| `VICTORY_OUTPUT=2560x1440` | Output size: 1280x720, 1664x936, 1920x1080, 2560x1440 or 3840x2160. 2560x1440 by default; with FSR 4, 3840x2160 unless set |
| `VICTORY_FULLSCREEN=1` | Borderless full screen |
| `VICTORY_FULLSCREEN_RES=2560x1440` | Its size, if not the screen's |
| `VICTORY_BVH_BUILDER=0` | No ray tracing |
| `VICTORY_BVH_HARDWARE=0` | Ray tracing without the card's own node test |
| `VICTORY_PAGES=0` | Title memory stays where it starts, RAM or card |
| `VICTORY_PAGE_PASS_MS`, `VICTORY_PAGE_MOVE_MB` | Paging interval and pass budget, default 400 ms and 32 MiB |
| `VICTORY_PAGE_ADAPTIVE=1` | Adjust the discretionary page budget using migration time and render-thread present intervals |
| `VICTORY_PAGE_SAMPLE=1`, `VICTORY_LOOP_PROBE=<shader hash prefix>` | Sample pages visited by a selected BVH traversal shader in a diagnostics build |
| `VICTORY_POOL_MOVE=1` | Drain occupied texture blocks under VRAM pressure |
| `VICTORY_CARD_PULL=0` | The CPU reads title memory on the card itself (about 100 MB/s) instead of by the card's copies |
| `VICTORY_PAGES_SEEN=1` | Also move to the card title pages it was only shown, never read hot (off: they filled VRAM at 8 MB/s) |
| `KEEP_FREE=4096` | MiB of RAM left to the rest of the system (default 8192); the game gets what is available less this, and stutters under 12 GiB |
| `VICTORY_FSR_4K=performance` | FSR 4 (quality, balanced or performance) to `VICTORY_OUTPUT`, 4K unless set, after `./setup.sh fsr4` |
| `VICTORY_FIDELITYFX_FRAMEGEN=1` | AMD frame generation (FSR 3.1) on top of `VICTORY_FSR_4K`. An interface the title presents on a plane of its own stays sharp; otherwise it is interpolated with the scene |
| `VICTORY_UI_PLANE=3840x2160` | Separate 4K HUD plane, including with host FSR |
| `VICTORY_FSR_HOST=1` | FSR 4 for the title's own upscaling at its own sizes, any profile (Series S: 720p to 1080p), after `./setup.sh fsr4` |
| `VICTORY_PRESENT_TIMING=1` | Log time spent in Present, successful render presents, SDK-generated frames and DXGI display timestamps where available |
| `VICTORY_SKIP_BINK=1` | Skip the title's movies that play once (logos, intro); `all` skips the looping menu backgrounds too (they stay dark). Off by default |
| `VICTORY_WARM=0` | Open the game without preparing pipelines first; they are made at first use |
| `VICTORY_PLACED_COPIED=1` | Share GPU-written mips with compatible placed views, including views made after a copy. Off by default |
| `VICTORY_KEEP_GPU_WRITTEN=1` | Preserve individual GPU-written mips through deferred title uploads. Enabled by `VICTORY_PLACED_COPIED=1` unless explicitly set to `0` |
| `MUTE=1` | No sound |

The residency log includes the duration of the last pass and the number of
pages demoted after a CPU access within two seconds of promotion. Use
`VICTORY_RT_STAMPS=1` in a diagnostics build to compare GPU dispatch timings
between runs. The BVH page samples locate shader accesses and report residency
at readback time. Compare runs with fixed paging settings to measure benefit.

Present timing reports successful render-thread calls and the SDK's generated
count for the current generator. DXGI timestamps are optional and one sample
can cover several display presents. Compare at the same save, output size and
refresh rate. At 60 Hz with one generated frame per rendered frame, the target
render interval is about 33.3 ms.

With `VICTORY_NATIVE_GRAPHICS=1`, native 0x1c8 pipelines cache variants by
bound target formats, depth, sample count and topology. The NGG translator
accepts fixed, directly drawn procedural triangles with a three-vertex,
one-primitive allocation and literal connectivity (0, 1, 2).

To compare raw SRV load reuse across branches, use `VICTORY_SHADER_OPT=63`
for the default passes and `VICTORY_SHADER_OPT=191` to add the experimental
pass. The shader cache keys include this setting. Compare the same capture
with warm pipelines and check both the resulting image and GPU frame time.

### Compare an Xbox frame with a Victory recording

The diagnostics build can compare the images in a completed `VICTORY_RECORD`
capture with SDR PNGs from the console. Match the game build, scene, camera,
output dimensions, SDR color space and frame order before comparing. For one
present, pass one opaque 8-bit RGB PNG. For a sequence captured with
`VICTORY_RECORD_FRAMES=N`, pass a directory containing `frame-1.png` through
`frame-N.png`, one Xbox reference per recorded present.

```sh
victory replay compare-xbox capture-1 xbox-frames --out comparison
```

Open `comparison/index.html` to see the Xbox reference, recorded Victory
image and difference mask for each present. By default any RGB difference
counts. `--threshold 3` highlights a pixel when any channel differs by more
than three 8-bit values. The report directory must be new.

The replay traces up to six regional peak differences per frame. Click an
image for coordinates, or select exact output pixels on a new run with
`--pixel 640,360 --pixel 900,500`. The table shows the last observed change
at each probe. The command log records list and command indices, pipeline
names where available, and raw texel values before and after each change.
These probes observe the presented texture. A final copy can lead back to an
intermediate texture through the ordinary `replay --pixel` tool. Writes of
identical values have no observable change. Each traced present reports
whether its replay reproduced the recorded RGB image. Image comparison also
works when GPU replay is unavailable. The comparison uses the capture and
reference PNGs independently of a game installation.

## Patches

`patches/` holds what changes in Mesa, vkd3d-proton and Wine
(`<name>.<submodule>.patch`: in a submodule of it). Edit under
`deps/<name>`, rebuild with `./setup.sh <name>`, save with
`tools/patch.sh <name>`.

## Credits

[VIctory](https://github.com/Marvisak/VIctory) by Marvisak and contributors;
upstream xmem work by [lobomfz](https://github.com/lobomfz/VIctory-xmem),
and NVIDIA tuning work by [CrumbleCode](https://github.com/CrumbleCode/VIctory-xmem-Nvidia).
The Linux/AMD lineage also includes [avatarmanz](https://github.com/avatarmanz/VIctory-7900XTX),
[fxceless](https://github.com/fxceless/victory-fork),
[DexNom](https://github.com/DexNom/VIctory),
[Belobug](https://github.com/Belobug/VIctory-Belobug-AMD),
[FQY55kai](https://github.com/FQY55kai/ZJOU-VICTORY),
[myokex](https://github.com/myokex/victory-amd),
[triippywhale](https://github.com/triippywhale/VIctory-7900XTX),
[trustno1-coder](https://github.com/trustno1-coder/VIctory-NVIDIA),
[PastiiJay](https://github.com/PastiiJay/klbf-lab), Geckomacabre,
cxy0072019-sketch and [gassy](https://codeberg.org/erry/coasting/src/branch/sex) for being a larper

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
