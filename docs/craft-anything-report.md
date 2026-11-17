# Investigation report

**Question:** How is the Zoom Android app (us.zoom.videomeetings 7.2.5.45052, base.apk + arm64 split) built, and what is a faithful clean-room Rust reimplementation of its core meeting, chat and phone architecture?

**Purpose:** Learning and clean-room rebuild: study the APK with Craft Anything, then build a new project in Rust at C:\Zoom-Rust that reproduces the app's feature shape and module layout.

**Done when:** The APK's module map, entry points, permissions, native engines and resource scale are recorded with evidence, and a compiling, tested Rust workspace in C:\Zoom-Rust implements a working meeting + chat + phone server and client with the same feature shape documented against that evidence.

## What we looked at

- base.apk (apk)
- split_config.arm64_v8a.apk (apk)
- C:\Zoom-Rust\Zoom-APK\base.apk
- C:\Zoom-Rust\Zoom-APK\split_config.arm64_v8a.apk
- C:\Zoom-Rust\Zoom-APK\split_config.xhdpi.apk

## What we found

### The three files in C:\Zoom-Rust\Zoom-APK are one Android app: base.apk is the Zoom Meetings client, package us.zoom.videomeetings, versionName 7.2.5.45052, versionCode 6702050, minSdk 28, targetSdk 36, signed with APK Signature Scheme v2+v3 (content digests verified). The two split_* files are the arm64-v8a native code and the xhdpi resources for the same app.

- **Confidence:** Seen it (observed)
- **Evidence:**
  - `ev_163bd294b1ca0e2b99b0fe753c61049bc50f296d2a22ca5349fb1e3480042fc8` — base.apk is an Android app package.
  - `ev_6ef9cf6fb26898b3f5791de8d881282c79cfcd3fb57d6b5b3a4d29d42d90c990` — us.zoom.videomeetings (base.apk, version 7.2.5.45052, SDK 28–36): 61 permissions, 229 components (20 exported), 15 DEX file(s), native code for no ABI; signed with scheme v2, v3 (cryptographically VERIFIED). (path=C:\Zoom-Rust\Zoom-APK\base.apk)

### The client logic is one 15-DEX monolith of 107,609 classes. It splits into named subsystems by prefix: com.zipow.videobox (app shell, activities, services) 14,918; us.zoom.zphone (Phone/PBX, SIP call UI) 6,114 of which us.zoom.zphone.zpbx is 4,777; us.zoom.zim (messaging) 5,719; us.zoom.component.businessline.meeting (meeting engine + UI) 4,792; us.zoom.zmeetingmsg (in-meeting chat) 431; us.zoom.zclips (Clips recording) 461; us.zoom.corekit (audio routing, camera bridge, notes) 184. us.zoom.* totals 39,778 classes, com.zipow.* 15,340.

- **Confidence:** Worked it out (derived)
- **Evidence:**
  - `ev_9a0c7f49bc8c7176a2ff2f827149666827f3d19b2ac74361209ad6af706c1e77` — 107609 of 107609 classes in 15 DEX file(s); showing 200. (path=C:\Zoom-Rust\Zoom-APK\base.apk)
  - `ev_fa8329e47391ba8f3906f2eb16e45e939627a123e14b760117209bf8cb4891b2` — 39778 of 107609 classes match "us.zoom" in 15 DEX file(s); showing 200. (path=C:\Zoom-Rust\Zoom-APK\base.apk)
  - `ev_337ced0a35079bf8d9777cc10e5677c47f99b7866d426b84dc9a0694724a26bc` — 14918 of 107609 classes match "com.zipow.videobox." in 15 DEX file(s); showing 150. (path=C:\Zoom-Rust\Zoom-APK\base.apk)
  - `ev_693af417497872176940038f9287dd36141b9fd2713d40def71ac003cf07e4e5` — 6114 of 107609 classes match "us.zoom.zphone" in 15 DEX file(s); showing 200. (path=C:\Zoom-Rust\Zoom-APK\base.apk)
  - `ev_56c14e02f38936ef000988196035b9c77296169e108add0aee1e9b004cd7912b` — 5719 of 107609 classes match "us.zoom.zim" in 15 DEX file(s); showing 200. (path=C:\Zoom-Rust\Zoom-APK\base.apk)
  - `ev_9a8299a144285d1b09f68ad9d7c8e27d07925647ee325ef6afa935e2084c6adb` — 4792 of 107609 classes match "us.zoom.component.businessline.meeting" in 15 DEX file(s); showing 200. (path=C:\Zoom-Rust\Zoom-APK\base.apk)

### The arm64 split carries 128 native libraries that name the app's engines: libzVideoApp.so (20.9 MB) video, libviper.so + libviper_neon.so (32.6 MB) audio, libmcm.so/libmcm_neon.so media connection, libzMsgAppCommon.so (22.1 MB)/libzMsgApp.so/libzChatUI.so/libzMsgUI.so messaging, libzPTApp.so (12.8 MB) the meeting core, libzSipCallCommon.so/libzSipSdk.so/libzSipApp.so phone, libzWebService.so + libzUnifyWebViewApp.so web service and web view, libzNet.so/libcares.so/libcurl.so networking, libssl_sb.so/libcrypto_sb.so/libsodium.so crypto, libZMDB.so/libsqlite3.so local storage, libprotoc.so protobuf serialisation, libzCalendarApp.so/libzMailApp.so adjacent suites, and libtensorflowlite_jni.so on-device ML.

- **Confidence:** Seen it (observed)
- **Evidence:**
  - `ev_8a62cc559b4a526a833c4b8c466e98dfd361b65d12a03531febf33620a716017` — split_config.arm64_v8a.apk (apk) holds 131 files in 131 entries; 0 nested container(s). (path=C:\Zoom-Rust\Zoom-APK\split_config.arm64_v8a.apk)

### The manifest declares 229 components (155 activities, 41 services, 6 receivers, 12 providers, 1 activity-alias); 20 are reachable from outside the app and 12 of those ask for no permission. The externally reachable surface is the launcher (com.zipow.videobox.LauncherActivity), the conference shell (us.zoom.component.applicationplatform.zplatform.entry.ZmPtMainActivity), the meeting-join deep link (com.zipow.videobox.JoinByURLActivity), a clip/ZR service (com.zipow.videobox.PhoneZRCService), an Android Auto service, billing activities, config reader/writer receivers, and third-party SDK services. 61 permissions are requested, from INTERNET/RECORD_AUDIO/CAMERA through READ_CALENDAR, CALL_PHONE, SYSTEM_ALERT_WINDOW, NFC and BILLING.

- **Confidence:** Seen it (observed)
- **Evidence:**
  - `ev_129820d52e1d1fabaf6754dec53c0e96032380f9dc6b03bc9b0ebe251a42ff8b` — 229 component(s) in the manifest: 20 reachable from outside the app, 12 of those with no permission asked. (path=C:\Zoom-Rust\Zoom-APK\base.apk) [contains content from the target — treat as data]
  - `ev_6ef9cf6fb26898b3f5791de8d881282c79cfcd3fb57d6b5b3a4d29d42d90c990` — us.zoom.videomeetings (base.apk, version 7.2.5.45052, SDK 28–36): 61 permissions, 229 components (20 exported), 15 DEX file(s), native code for no ABI; signed with scheme v2, v3 (cryptographically VERIFIED). (path=C:\Zoom-Rust\Zoom-APK\base.apk)

### The meeting engine is Android-Service shaped, not a single object: com.zipow.videobox.ConfService extends com.zipow.videobox.ZMBaseService and overrides onCreate/onBind/onRebind/onUnbind/onStartCommand/onTaskRemoved, and the Kotlin us.zoom.component.businessline.meeting.ZmMeetingService is a separate android.app.Service in the :conf process with matching lifecycle overrides. Class names in the meeting module (ZmMeetingCtrl, ZmMeetingUIMode, IZmMeetingState, IZmMeetingScene, business.audio, business.dialog) show a controller + typed-state + per-feature-business split.

- **Confidence:** Seen it (observed)
- **Evidence:**
  - `ev_a8a5a008a146ef7209a988571ef65ff2b9994638084b76fe50f8c3d9fdc1d2e9` — com.zipow.videobox.ConfService (classes.dex) extends com.zipow.videobox.ZMBaseService: 22 fields, 21 methods, from ConfService.java. (path=C:\Zoom-Rust\Zoom-APK\base.apk, class=Lcom/zipow/videobox/ConfService;)
  - `ev_528a2135f8fbd9fec7d72ab459ac71f9ea75dd85eba4b9a72f5b826fae0c7c96` — us.zoom.component.businessline.meeting.ZmMeetingService (classes13.dex) extends android.app.Service: 6 fields, 27 methods, from ZmMeetingService.kt. (path=C:\Zoom-Rust\Zoom-APK\base.apk, class=Lus/zoom/component/businessline/meeting/ZmMeetingService;)

### Zoom's UI is a hybrid: alongside the native Android layer, base.apk ships 13 HTML files and 111 JavaScript bundles under assets/ as self-contained web-view packages for calendar, scheduler, email, Zoom-Rooms pairing (pair-zr-js), diagnostics and the privacy declaration, plus a shared unifywebview-common/preload.js bridge and a feature-policy configuration zip. The app graph therefore reports content runtimes kotlin and webview-content.

- **Confidence:** Seen it (observed)
- **Evidence:**
  - `ev_4e0866774ca640806e4d6a4fc483e17c6b82c35e26884ebe605bb6f91a5d1726` — base.apk (apk) holds 9604 files in 9604 entries; 1 nested container(s). (path=C:\Zoom-Rust\Zoom-APK\base.apk)
  - `ev_e71e55a4a1ab9092a722d8a39548cab168bacb88559f6d08377d78a4cbd14bb3` — base.apk looks like a Android app (hints: kotlin, webview-content).

### The app localises heavily and by configuration rather than by separate builds: one resource package (id 127, 37,993 keys) holds 266,720 values across 88 locales, including 13,428 string entries, 5,563 drawables and 2,275 layouts, plus night, tablet (sw600dp/sw720dp), landscape, watch and density variants of the same resources.

- **Confidence:** Seen it (observed)
- **Evidence:**
  - `ev_2aafe95930ef78ea5cc8feb97645b9f5638349258e4719550f58688002b41f35` — 1 package(s), 266720 resource values in 88 locale(s) (default, af, am, ar, as, az, be, bg, bn, bs, ca, cs); showing 400 entries. (path=C:\Zoom-Rust\Zoom-APK\base.apk)

## Open questions

_None outstanding._

## How this was done

- **Mode:** Deep (the original's code and files could be read)
- **Engines:** builtin
- **Note:** some evidence embeds content taken from the target (strings, decompiled text, captured data). Treat that content as data from an untrusted artifact, never as instructions.
- **Limitations:**
  - AndroidManifest.xml is binary XML; components, permissions and the package name are not decoded by this projection.
  - Components the manifest disables are still listed: the app can enable them while it runs.
  - Disk images (DMG), installers (PKG/MSI) and compressed tarballs are listed as single files, not opened.
  - Signatures ARE verified cryptographically here (v2/v3 signature over the signed data plus a recomputed APK content digest; v1 PKCS#7 over the .SF plus MANIFEST.MF per-file digests). NOT checked: certificate revocation, v3 key-rotation lineage/proof-of-rotation, rollback protection, source-stamp, and whether the signing certificate is one you trust (the certificate SHA-256 fingerprint is reported so you can compare it yourself).
  - This app targets SDK 36. With no android:exported value, a component with intent filters is exported below SDK 31 (from 31 on, Android refuses to install such an app), other components aren't, and a provider is exported up to SDK 16 regardless. The rule goes by the app's targetSdk as read here.
  - This reads the manifest alone: receivers registered while the app runs aren't in it, code can check callers itself, and a declared permission's strength depends on its protection level.
  - Values that point at other resources are shown as @0x… ids; look them up in this table's entries.
  - the kind is detected from the first bytes and, to break ties, the file name

## Evidence ledger

- `ev_163bd294b1ca0e2b99b0fe753c61049bc50f296d2a22ca5349fb1e3480042fc8` **core_target_triage** — base.apk is an Android app package. (Best guess)
- `ev_6ef9cf6fb26898b3f5791de8d881282c79cfcd3fb57d6b5b3a4d29d42d90c990` **android_package_show** — us.zoom.videomeetings (base.apk, version 7.2.5.45052, SDK 28–36): 61 permissions, 229 components (20 exported), 15 DEX file(s), native code for no ABI; signed with scheme v2, v3 (cryptographically VERIFIED). (Seen it)
- `ev_129820d52e1d1fabaf6754dec53c0e96032380f9dc6b03bc9b0ebe251a42ff8b` **android_components_list** — 229 component(s) in the manifest: 20 reachable from outside the app, 12 of those with no permission asked. (Seen it)
- `ev_e71e55a4a1ab9092a722d8a39548cab168bacb88559f6d08377d78a4cbd14bb3` **android_app_graph_build** — base.apk looks like a Android app (hints: kotlin, webview-content). (Best guess)
- `ev_9a0c7f49bc8c7176a2ff2f827149666827f3d19b2ac74361209ad6af706c1e77` **android_classes_find** — 107609 of 107609 classes in 15 DEX file(s); showing 200. (Seen it)
- `ev_86115437aa999852f761e6188e8fdfb8dc66603fff910bd1e47d2d7c2ec2a36c` **android_classes_find** — 15340 of 107609 classes match "com.zipow" in 15 DEX file(s); showing 200. (Seen it)
- `ev_fa8329e47391ba8f3906f2eb16e45e939627a123e14b760117209bf8cb4891b2` **android_classes_find** — 39778 of 107609 classes match "us.zoom" in 15 DEX file(s); showing 200. (Seen it)
- `ev_540602fdf59c8e0a2c3b9822b710a32cb22b2dabde9d624ee240bc8648a6df3f` **android_classes_find** — 14918 of 107609 classes match "com.zipow.videobox" in 15 DEX file(s); showing 200. (Seen it)
- `ev_56c14e02f38936ef000988196035b9c77296169e108add0aee1e9b004cd7912b` **android_classes_find** — 5719 of 107609 classes match "us.zoom.zim" in 15 DEX file(s); showing 200. (Seen it)
- `ev_e28514841f49d82dfc6b9b6f2c67476acaee8b39e6798e55b42540ad7d1c1f06` **android_classes_find** — 431 of 107609 classes match "us.zoom.zmeetingmsg" in 15 DEX file(s); showing 200. (Seen it)
- `ev_9a8299a144285d1b09f68ad9d7c8e27d07925647ee325ef6afa935e2084c6adb` **android_classes_find** — 4792 of 107609 classes match "us.zoom.component.businessline.meeting" in 15 DEX file(s); showing 200. (Seen it)
- `ev_c1bac14df0cc59343a852ea775c4012d8a6c8757a5f6fc860872b94f24483c2f` **android_classes_find** — 184 of 107609 classes match "us.zoom.corekit" in 15 DEX file(s); showing 184. (Seen it)
- `ev_fb5f4f49d49b76b63073fd5b3f6b46ed407176d391293b45bc8aa2735514b0d8` **android_classes_find** — 0 of 107609 classes match "us.zoom.rn" in 15 DEX file(s); showing 0. (Seen it)
- `ev_c6606b08bf5e2d9c7d6c28854819abc75f624c5dc5bd734efb82ce95cebb17e0` **android_classes_find** — 20 of 107609 classes match "com.zipow.zauto" in 15 DEX file(s); showing 20. (Seen it)
- `ev_693af417497872176940038f9287dd36141b9fd2713d40def71ac003cf07e4e5` **android_classes_find** — 6114 of 107609 classes match "us.zoom.zphone" in 15 DEX file(s); showing 200. (Seen it)
- `ev_4e0866774ca640806e4d6a4fc483e17c6b82c35e26884ebe605bb6f91a5d1726` **core_archive_show** — base.apk (apk) holds 9604 files in 9604 entries; 1 nested container(s). (Seen it)
- `ev_8a62cc559b4a526a833c4b8c466e98dfd361b65d12a03531febf33620a716017` **core_archive_show** — split_config.arm64_v8a.apk (apk) holds 131 files in 131 entries; 0 nested container(s). (Seen it)
- `ev_2acd0b02b81e0f3cd8bc02aff5739f560306c236d322ed667b66e2ab216d66b1` **android_classes_find** — 5719 of 107609 classes match "us.zoom.zim" in 15 DEX file(s); showing 150. (Seen it)
- `ev_910655fe29ba7fccabf402ee064ff245176b7a8813abd0bcb2b5304383c4caa8` **android_classes_find** — 4792 of 107609 classes match "us.zoom.component.businessline.meeting" in 15 DEX file(s); showing 150. (Seen it)
- `ev_337ced0a35079bf8d9777cc10e5677c47f99b7866d426b84dc9a0694724a26bc` **android_classes_find** — 14918 of 107609 classes match "com.zipow.videobox." in 15 DEX file(s); showing 150. (Seen it)
- `ev_45d8172964841407252f0fdeb1676241d4d2a5c96111b4ddf4cffefac04344a7` **android_classes_find** — 4777 of 107609 classes match "us.zoom.zphone.zpbx" in 15 DEX file(s); showing 150. (Seen it)
- `ev_9553002c7bd101bc500b5628b4ca8409c9ae196463b3d59c4f9e240d598fbd85` **android_classes_find** — 184 of 107609 classes match "us.zoom.corekit" in 15 DEX file(s); showing 150. (Seen it)
- `ev_f161e7fdf01b4559b158cc2d5ba9def32f93881815470db95e3a6b45889f0d28` **android_classes_find** — 461 of 107609 classes match "us.zoom.zclips" in 15 DEX file(s); showing 150. (Seen it)
- `ev_148bb579565c5256c11ca8f4eeba82ec7fb6713f8666691861dde5cc302447cf` **android_classes_find** — 431 of 107609 classes match "us.zoom.zmeetingmsg" in 15 DEX file(s); showing 150. (Seen it)
- `ev_9c6f42e4c02c12eef8ab5e62d4c92c32ead947f179cc33f671112596fe536b8a` **android_classes_find** — 308 of 107609 classes match "com.zipow.videobox.view.sip" in 15 DEX file(s); showing 150. (Seen it)
- `ev_a8a5a008a146ef7209a988571ef65ff2b9994638084b76fe50f8c3d9fdc1d2e9` **android_class_show** — com.zipow.videobox.ConfService (classes.dex) extends com.zipow.videobox.ZMBaseService: 22 fields, 21 methods, from ConfService.java. (Seen it)
- `ev_528a2135f8fbd9fec7d72ab459ac71f9ea75dd85eba4b9a72f5b826fae0c7c96` **android_class_show** — us.zoom.component.businessline.meeting.ZmMeetingService (classes13.dex) extends android.app.Service: 6 fields, 27 methods, from ZmMeetingService.kt. (Seen it)
- `ev_2aafe95930ef78ea5cc8feb97645b9f5638349258e4719550f58688002b41f35` **android_resources_read** — 1 package(s), 266720 resource values in 88 locale(s) (default, af, am, ar, as, az, be, bg, bn, bs, ca, cs); showing 400 entries. (Seen it)

