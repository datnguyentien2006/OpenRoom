# Brief

**Question:** How is the Zoom Android app (us.zoom.videomeetings 7.2.5.45052, base.apk + arm64 split) built, and what is a faithful clean-room Rust reimplementation of its core meeting, chat and phone architecture?

**Purpose:** Learning and clean-room rebuild: study the APK with Craft Anything, then build a new project in Rust at C:\Zoom-Rust that reproduces the app's feature shape and module layout.

**Targets:**
- C:\Zoom-Rust\Zoom-APK\base.apk
- C:\Zoom-Rust\Zoom-APK\split_config.arm64_v8a.apk
- C:\Zoom-Rust\Zoom-APK\split_config.xhdpi.apk

**Constraints:**
- Deep mode: the APK's code, files, resources and native libraries are read
- No Zoom assets, string resources, certificates, endpoints or trade dress are copied into the rebuild
- The rebuild is Rust, standard library only (no third-party crates), so it builds offline
- The rebuild is behaviour-shaped, not byte-compatible: it never talks to Zoom's servers

**Done when:** The APK's module map, entry points, permissions, native engines and resource scale are recorded with evidence, and a compiling, tested Rust workspace in C:\Zoom-Rust implements a working meeting + chat + phone server and client with the same feature shape documented against that evidence.
