# Spout2 SDK 2.007.017 — the SpoutDX sender sources (vendored)

`build.rs` builds the sender from these files (the `cc` crate, Microsoft's compiler, only for
Windows), together with the calls into it, `src/win/shim.cpp`.

- **Upstream:** Spout2 by Lynn Jarvis, https://github.com/leadedge/Spout2
- **Version:** 2.007.017 (git tag `2.007.017`, release
  https://github.com/leadedge/Spout2/releases/tag/2.007.017)
- **Licence:** BSD 2-Clause, `LICENSE` here (the repository root's `LICENSE`
  of that tag). Every source file carries the same notice in its header.
- **Unmodified:** every file is byte for byte the tag's file. Nothing here is
  edited; a change of behaviour goes in the shim.

## Files

Exactly the sources of upstream's `SpoutDX_static` library (CMake
`SPOUTSDK/SpoutDirectX/SpoutDX/CMakeLists.txt`, `SpoutDX_SOURCES` and
`SpoutDX_HEADERS`), copied flat into this one folder. `SpoutDX.h` then takes
its same-folder include branch (`__has_include("SpoutCommon.h")`).

| File | Upstream path |
|---|---|
| `SpoutDX.cpp`, `SpoutDX.h` | `SPOUTSDK/SpoutDirectX/SpoutDX/` |
| `SpoutCommon.h` | `SPOUTSDK/SpoutGL/` |
| `SpoutCopy.cpp`, `SpoutCopy.h` | `SPOUTSDK/SpoutGL/` |
| `SpoutDirectX.cpp`, `SpoutDirectX.h` | `SPOUTSDK/SpoutGL/` |
| `SpoutFrameCount.cpp`, `SpoutFrameCount.h` | `SPOUTSDK/SpoutGL/` |
| `SpoutSenderNames.cpp`, `SpoutSenderNames.h` | `SPOUTSDK/SpoutGL/` |
| `SpoutSharedMemory.cpp`, `SpoutSharedMemory.h` | `SPOUTSDK/SpoutGL/` |
| `SpoutUtils.cpp`, `SpoutUtils.h` | `SPOUTSDK/SpoutGL/` |
| `LICENSE` | `LICENSE` (repository root) |

`spoutDX` (the sender) keeps a `spoutCopy` member and its `.cpp` also holds
the receiver functions, so all seven `.cpp` files link even though only the
sender path runs.

## Build flags (from upstream's own builds)

- `SPOUT_BUILD_STATIC` (CMake's static library), `NDEBUG` (CMake Release).
- Multibyte: no `UNICODE` / `_UNICODE` (the vcxproj's `CharacterSet`).
- `/std:c++17` (the x64 Release vcxproj's `LanguageStandard`).
- `/EHsc`: the SDK uses try/catch, and `cc` adds no exception model for MSVC.
- Compiler warnings off for these files (they are not ours to fix).

## Bumping the SDK

1. Download the new tag's source
   (`https://github.com/leadedge/Spout2/archive/refs/tags/<tag>.tar.gz`) and
   read its `SpoutDX_SOURCES` / `SpoutDX_HEADERS`: if the list changed, change
   this folder and `build.rs` to match.
2. Copy the files over these, unmodified, and the root `LICENSE`.
3. Compare everything that `src/win/shim.cpp` calls: `spoutDX::SendTexture` (whose steps
   `WholePictures::Send` repeats), `CheckSender` (whether it still leaves the old texture on the card
   when the size changes, and says nothing when the entry could not be written: `LetGo`, `IsTold`), `SetSenderName`, `GetName`, `IsInitialized`,
   `ReleaseSender`, `OpenDirectX11`, the public member `spoutDX::sendernames`, and
   `spoutSenderNames::RegisterSenderName` / `ReleaseSenderName` / `CleanSenders` /
   `GetSenderNames` / `FindSender(const char*)` (upstream says about the last "Used for testing -
   may be removed"; that it looks only at the entries of its own object keeps a sender that is given
   up from taking away somebody else's). Also the layout of `SharedTextureInfo` and of the list
   `SpoutSenderNames`, which `src/names.rs` reads, and the names of the locks in `src/lock.rs`.
   And whether anything but `SpoutMessageBox` calls `TaskDialogIndirect`: the shim takes its place.
4. Write the new version here and in `src/lib.rs`. The tests on Windows (`src/win/tests.rs`) decide.
