# vstack

Shared video libraries. Start with `docs/HANDOVER.md`.

## Playbook router

- CI, mutation testing, profiles → `.claude/rules/ci-mutants.md` (auto-loads on its `paths:`)
- JPEG XS send pacing, congestion, its bench → `.claude/rules/jxs-pace.md` (auto-loads on its `paths:`)
- NDI SDK FFI (av-ndi) → `.claude/rules/av-ndi.md` (auto-loads on its `paths:`)
- vdisplay service (NDI → HDMI + ALSA) → `.claude/rules/vdisplay.md` (auto-loads on its `paths:`)
- cambox: camera-box's capture program and probe tools (vstack#72) → `.claude/rules/cambox.md` (auto-loads on its `paths:`)
