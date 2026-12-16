# OPENROOM — AI PROJECT MEMORY & SYSTEM RULES

> **Interim checkout note (rename Phase 5 pending):** the repository folder is still `C:\Zoom-Rust` while the OpenRoom rename lands. Scripts derive the checkout root dynamically (script-relative paths or `ToWslPath`), so they work from either folder name; `C:\OpenRoom` references in this file describe the post-handoff layout. The outer folder rename to `C:\OpenRoom` is the final manual handoff step after closing OpenCode.

> **Tài liệu bộ nhớ dự án (Agent Memory / System Rules)** được trích xuất và tổng hợp toàn diện từ phiên làm việc kỹ thuật giữa chủ sở hữu dự án và Claude (59 lượt trao đổi kỹ thuật chuyên sâu). Tài liệu được chuẩn hoá để nạp trực tiếp vào System Prompt / Rule File của AI Coding Agents (Cursor `.cursorrules`, Claude Projects `CLAUDE.md`, Antigravity, OpenCode, Craft Anything).

---

## 1. PROJECT TOPOLOGY & WORKSPACE PATHS

| Thành phần / Module | Đường dẫn cục bộ / Remote | Vai trò & Đặc tả |
| :--- | :--- | :--- |
| **Workspace chính** | `C:\OpenRoom` | Toàn bộ mã nguồn dự án OpenRoom (Rust backend + TypeScript/HTML frontend). |
| **Git Remote** | `https://github.com/datnguyentien2006/openroom-td.git` | Private repository. Được phép push khi đã quét sạch mã nhạy cảm (`sensitive-pattern scan`). |
| **Framework nghiên cứu** | `C:\craft-anything` | Nghiên cứu APK Zoom gốc (`us.zoom.videomeetings` v7.2.5.45052), tạo ledger bằng chứng và phân tích kiến trúc. |
| **UI Prototypes** | `C:\OpenRoom\docs\ui\prototype\` | 4 file HTML giao diện mẫu chuẩn: `1_welcome_portal.html`, `2_room_dashboard_qr.html`, `3_prejoin_lobby.html`, `4_meeting_room.html`. |
| **Cấu hình định danh** | `C:\OpenRoom\IDENTITY.toml` | Nơi tập trung duy nhất quản lý tên sản phẩm ("OpenRoom"), prefix crate (`openroom-*`), và metadata. |
| **Môi trường chạy chính** | **WSL2 (Ubuntu Linux)** | Toàn bộ lệnh build, clippy, test, và openroomd daemon chạy trong WSL2 để tránh xung đột bảo mật Windows. |
| **Entry Point Script** | `C:\OpenRoom\scripts\*.ps1` | Các script PowerShell điều khiển chạy từ host Windows (ví dụ: `scripts\e2e.ps1`, `scripts\gate.ps1`). |

---

## 2. PHÁP LÝ & NGUYÊN TẮC CLEAN-ROOM (BẮT BUỘC)

1. **Clean-Room Tuyệt đối**:
   - Chỉ tái hiện lại **chức năng** của Zoom.
   - **Tuyệt đối cấm**: Không sử dụng logo, asset, chuỗi bản quyền, biểu tượng thương hiệu của Zoom; không sao chép code decompile từ APK; không cố gắng tương thích giao thức độc quyền của Zoom.
   - Sử dụng bộ icon riêng (`web/src/icons.ts` - 24×24 SVG stroke set) và nhận diện thương hiệu trung tính.
2. **Quản lý tên sản phẩm ("OpenRoom")**:
   - Tên thương mại tạm thời là "OpenRoom" (tên nội bộ OpenRoom).
   - Tên sản phẩm, nhãn hiển thị và package identifier bắt buộc phải khai báo tập trung tại `IDENTITY.toml` và các file cấu hình tương ứng, tuyệt đối không rải rác hardcode trong code để dễ đổi tên khi public.
3. **Vệ sinh Repo & Bảo mật Git**:
   - Thư mục `Zoom-APK/`, các file binary `.apk`, `.dex`, `.so`, file khóa `.pem`, `.key`, và `openroomd.toml` thật có thông tin nhạy cảm bắt buộc nằm trong `.gitignore`.
   - Trước mỗi lần commit hoặc push: chạy kiểm tra `git ls-files` và quét pattern nhạy cảm (`sensitive-pattern scan`). Tuyệt đối không tự ý viết lại lịch sử git (`force push` / `rewrite history`).

---

## 3. MÔI TRƯỜNG THỰC THI & RÀNG BUỘC WINDOWS (CRITICAL INVARIANTS)

1. **Smart App Control (SAC) trên Windows 11**:
   - **CẬP NHẬT 2026-11-25**: SAC đã **TẮT** trên máy Windows này (người dùng tự thực hiện). Binary `.exe` native build tại chỗ, chưa ký, **không còn bị SAC chặn** — đây là điều kiện để bring-up `openroom-desktop.exe`.
   - Lịch sử: SAC từng chặn thực thi binary `.exe` mới build chưa có chữ ký số uy tín (Event ID 4551).
   - **Quy tắc bất biến (vẫn giữ)**: KHÔNG BAO GIỜ tự đề xuất hoặc tìm cách tắt SAC trên máy người dùng. Lần tắt này do người dùng thực hiện và ra lệnh ghi lại; tắt SAC không bật lại được nếu không cài lại Windows.
2. **Môi trường Build & Test: WSL2**:
   - WSL2 là môi trường build/test chính cho Rust. `CARGO_TARGET_DIR` đặt trên Linux filesystem để tối ưu tốc độ I/O.
   - Windows đóng vai trò chạy trình duyệt client, Playwright, và đóng gói; **mục tiêu sản phẩm là desktop 100% Rust trên Windows + Linux**.
   - Toolchain MSVC (`x86_64-pc-windows-msvc`) đang được chuẩn bị trên host Windows (2026-11-25) cho bring-up native; WSL2 vẫn là nơi build/test cho tới khi đó.
3. **Mạng WSL2 & Local TLS (mkcert)**:
   - WebRTC `getUserMedia` bắt buộc phải chạy trong **Secure Context** (HTTPS hoặc `localhost`).
   - Sử dụng `mkcert` cấp chứng chỉ TLS cục bộ cho máy dev. Khóa bí mật `rootCA-key.pem` tuyệt đối không đưa vào repo git.
   - Địa chỉ IP của WSL2 thay đổi sau mỗi lần khởi động lại máy; chứng chỉ SAN cần được cập nhật khi cần.
   - Mạng WSL2 giữ chế độ NAT mặc định. Thử nghiệm trên thiết bị LAN thứ 2 (điện thoại) bị đánh dấu **BLOCKED** cho đến khi có giải pháp VPS/TURN công khai.

---

## 4. KIẾN TRÚC HỆ THỐNG & SFU MEDIA PLANE

### 4.1. Phân tầng Workspace Crate (ADR-0011)
- `openroom-domain`: Thực thể nghiệp vụ thuần túy (User, Room, Entitlements, Roles, MuteMode). Không I/O, không network, không hardcode bất kỳ con số giới hạn nào.
- `openroom-app`: Xử lý nghiệp vụ ứng dụng: Argon2id hashing, quản lý phòng, hub fan-out sự kiện không nghẽn, kiểm tra quyền hạn server-side cho mọi thao tác của Host.
- `openroom-http`: Adapter giao tiếp mạng: HTTP API, WebSocket signaling qua Axum, trao đổi SDP, phục vụ web static asset kèm bộ lọc chống tấn công Path Traversal.
- `openroom-proto`: Hợp đồng wire dùng chung — mọi body REST và message WebSocket, chỉ phụ thuộc `serde` + `serde_json`. Server và cả hai client đọc cùng một định nghĩa, nên một field đổi tên là lỗi biên dịch chứ không phải lỗi im lặng (ADR-0023).
- `openroomd`: Binary daemon thực thi chính, khởi tạo qua cấu hình `openroomd.toml`.
- `openroom-client-core` / `openroom-client-media` / `openroom-desktop`: Client desktop Rust (iced, không web runtime) chạy song song với client web, không thay thế. Ở M0 mới có nền móng — state machine join, frame I420, trait capture/playback, cửa sổ + token thiết kế; đồ thị phụ thuộc giữa các crate được **test cưỡng chế**, không chỉ ghi trong tài liệu (ADR-0023).
- `web/`: Toàn bộ mã nguồn giao diện người dùng.

### 4.2. SFU Media Plane (WebRTC)
- **Thư viện WebRTC**: Dùng crate `str0m` (Rust thuần).
- **Video Codec (ADR-0009)**: **H.264 + Opus**. Duy nhất một codec video cho mỗi phòng họp (không trộn lẫn codec giữa các layer simulcast).
- **Simulcast**: 2 layer rid:
  - `q` (quarter / 180p): Dành cho thumbnail / ô nhỏ.
  - `h` (half / 360p): Dành cho người đang phát biểu / tiêu điểm.
  - Tỷ lệ bitrate lớp đạt ~7:1; hỗ trợ chuyển đổi layer tức thì kèm tín hiệu PLI (Picture Loss Indication) yêu cầu keyframe khi đổi rid.
- **Chính sách Layer theo Người nhận (Per-receiver Layer Policy)**:
  - Tối đa 6 ô video hàng đầu hiển thị ở 360p (`h`), các ô còn lại hiển thị ở 180p (`q`).
- **Quy mô & Dung lượng (Capacity Pivot)**:
  - **Mục tiêu hiện tại**: **~20 người tham gia đồng thời** (điều chỉnh từ mục tiêu cũ 100 người).
  - Với 20 người (~380 luồng nhận, ~32k gói/giây egress), SFU đơn luồng đo được **0.24 core** của luồng media (144.6 Mbps egress, 0 mất gói trong 1.95M datagram), tức còn ~3.5-4x headroom.
- **Trần đo được: ~100k pps** (97-107k qua 3 lần chạy) / **~429 Mbps** trên một luồng, ở 40 người; 30 người = 0.59 core, 60 người làm nghẽn luồng và rớt phiên. Đây là **đo trên loopback bằng bộ sinh tổng hợp trên laptop này**, không phải mạng thật (S6: `docs/perf/s6-load.md`).
  - **Hoãn sharding SFU (ADR-0010)**: Không cần chia nhỏ worker SFU lúc này. Chỉ cần load test đo đạc ở các mốc 20, 30, 40, 60 người để xác định headroom.
  - **Thời lượng cuộc họp**: Mặc định **không giới hạn thời gian (Unlimited)**, cấu hình hỗ trợ tùy chọn trần 30 giờ.

### 4.3. Kiến trúc Frontend UI Shell (ADR-0013)
- **TypeScript thuần + Native DOM** (đóng gói bằng esbuild):
  - Spike S2b chứng minh Rust/WASM qua `web-sys` chậm hơn 1.25x - 1.6x so với Native DOM JS khi thao tác hàng nghìn node giao diện gallery, đồng thời tăng kích thước bundle.
  - Tổng kích thước JS + CSS + HTML gzipped chỉ ~20 KB (thấp hơn rất nhiều so với trần ngân sách 150 KB gzip).
  - Không dùng các framework nặng (React/Vue/Angular). Giữ logic UI độc lập với CSS để tương lai nếu cần chuyển sang Leptos/Dioxus (Rust WASM) thì toàn bộ CSS vẫn tái sử dụng được 100%.
  - **Spike S7 + ADR-0021 (Rune WebGPU-canvas) — NO-GO**: `docs/perf/s7-rune.md` đo được wasm 2,49 MB gzip (16,6× trần 150 KB), canvas trắng trên WebKit (proxy Safari), a11y là mirror DOM sinh tự động (axe 2 lỗi + 1 incomplete `color-contrast`), còn input/video vẫn phải là DOM. Đo kèm hai khung **DOM-Rust** cho cùng form welcome (cùng profile, cùng `--remove-name-section`): **Leptos CSR = 45 KB gzip (0,30× trần, axe 0 lỗi)** và **Dioxus web = 200 KB gzip (1,33×)**. Kết luận: nếu muốn "frontend là Rust" thì đi theo **framework DOM-Rust (Leptos)**, KHÔNG port sang WebGPU canvas; port vẫn chưa bắt đầu và cần phê duyệt của operator.

---

## 5. CHẾ ĐỘ ẨN DANH & ĐẶC TẢ PHÒNG HỌP (ANONYMOUS MODE SPEC)

Để tối ưu cho môi trường phát triển cục bộ (chạy local), dự án chuyển sang mô hình **Không cần Đăng ký / Đăng nhập**:

1. **Cấu hình `auth_mode`**:
   - `[meetings] auth_mode = "anonymous" | "accounts"` (mặc định: `anonymous`).
   - Mã nguồn phần quản lý tài khoản cũ vẫn được biên dịch và chạy test bình thường, nhưng ở trạng thái ngủ (dormant).
2. **Luồng tạo và vào phòng**:
   - **Host**: Nhập **Room ID tự chọn**, **Mật khẩu phòng**, và **Tên hiển thị (Display Name)**.
   - Sau khi tạo thành công, giao diện chuyển sang **Màn hình chia sẻ (Share Screen)**: Hiển thị mã QR tự động sinh, Room ID, Password, Link mời, kèm các nút Sao chép (Copy) tiện lợi.
   - **Guest**: Vào phòng bằng cách quét mã QR (mở link tự điền thông tin) hoặc nhập thủ công Room ID + Password + Tên hiển thị.
3. **Quy tắc Room ID & Password**:
   - **Room ID**: Cho phép chữ cái, chữ số, ký tự đặc biệt (`!@#$%^&*-_+=`), hỗ trợ Unicode (chuẩn hóa NFC). Độ dài 4-64 ký tự. Cấm khoảng trắng, ký tự điều khiển, ký tự đổi chiều văn bản (bidi) và các ký tự vô hình (Unicode category Cf).
   - **Mật khẩu phòng**: Tối thiểu 8 ký tự, tối đa 128 ký tự. Chỉ lưu trữ hash Argon2id (kể cả trong file snapshot lưu trữ). So khớp hằng số thời gian (constant-time). Có nút sinh mật khẩu ngẫu nhiên (`crypto.getRandomValues`).
   - **Bảo mật phản hồi**: Lỗi "Không tìm thấy phòng" và "Sai mật khẩu" trả về **thông điệp và thời gian xử lý giống hệt nhau** để chống tấn công dò tìm Room ID (enumeration oracle).
4. **Tách biệt Danh tính Công khai và Token Bí mật (Security Invariant)**:
   - **Mã định danh công khai (`public_id`)**: Ngẫu nhiên, hiển thị trong danh sách người tham gia, là đích nhắm của các thao tác Host (mute, kick, transfer).
   - **Token bí mật (`secret_token`)**: Chuỗi ngẫu nhiên 128-bit, lưu trong `sessionStorage` của client. Server chỉ lưu SHA-256 hash của token trong bộ nhớ/snapshot.
   - Truyền token qua WebSocket: Client gửi header `Sec-WebSocket-Protocol: ["or.v1", "or.auth.<token>"]`. Server chỉ chọn phản hồi `or.v1` để đảm bảo token không bao giờ bị phản hồi ngược lại. Không bao giờ ghi token vào log.
5. **Mã QR và Link tham gia**:
   - Link mời chứa ID và mật khẩu trong **URL FRAGMENT (`#join=...`)**, tuyệt đối không đặt trong Query String (`?pwd=...`).
   - Client đọc fragment, giải mã thông tin và gọi ngay `history.replaceState` để xóa sạch fragment khỏi thanh địa chỉ trình duyệt, đảm bảo mật khẩu không lọt vào server log hay browser history.
   - Trình sinh mã QR: Sử dụng thư viện `qrcode-generator` (giấy phép MIT), kiểm thử giải mã tự động bằng `jsqr` (Apache-2.0).

---

## 6. ĐẶC TẢ GIAO DIỆN & TRUNG THỰC HÌNH ẢNH (UI PARITY SPEC)

Bốn file HTML trong `docs/ui/prototype/` là **ĐẶC TẢ HÌNH ẢNH CHUẨN** (Visual Specification) của OpenRoom:

1. **Danh mục 4 Màn hình chính**:
   - `1_welcome_portal.html`: Cổng chào (Tạo phòng họp / Vào phòng họp).
   - `2_room_dashboard_qr.html`: Bảng điều khiển chia sẻ phòng (Mã QR, sao chép ID, mật khẩu, link mời, nút bắt đầu cuộc họp).
   - `3_prejoin_lobby.html`: Phòng chờ trước khi vào (Xem trước camera/micro, kiểm tra thiết bị, trạng thái mute ban đầu).
   - `4_meeting_room.html`: Phòng họp chính (Khung hiển thị video gallery/speaker, thanh điều khiển dưới chân trang, danh sách người tham gia, menu mở rộng, xác nhận rời phòng).
2. **Quy chuẩn Visual & CSS**:
   - Sử dụng chính xác bảng biến CSS `:root`: bo góc `6px / 12px / 18px`, bóng đổ, font stack hệ thống (`-apple-system`, `Segoe UI`, Roboto). Không dùng web font ngoài.
   - Màn hình đón tiếp / chia sẻ / pre-join mang phong cách sáng tối giản (monochrome). Màn hình phòng họp mang phong cách nền tối (dark stage).
   - **Độ tương phản**: Màu xám phụ `--text-subtle` tối thiểu là `#767676` hoặc đậm hơn để đạt chuẩn WCAG AA (tương phản $\ge 4.5:1$).
3. **Loại bỏ Hoàn toàn các Thành phần Giả mạo & Cam kết Sai sự thật**:
   - **Tuyệt đối không đưa vào**:
     - Các tuyên bố "E2EE", "P2P Mesh", "AES-GCM" hoặc checkbox "Mã hóa đầu cuối" (hệ thống là WebRTC SFU được mã hóa đường truyền DTLS-SRTP, không phải E2EE). Chỉ được ghi *"Encrypted in transit"*.
     - Dữ liệu giả: Người tham gia ảo "Sarah Jenkins", đoạn chat mẫu, đồng hồ giả bắt đầu từ 14:32, nhãn "1080p 60fps", thanh đo mic nhảy ngẫu nhiên.
     - Hộp thoại quét QR giả lập bằng canvas trong trang (người dùng dùng camera điện thoại thật để quét).
     - Lưu trữ mật khẩu dạng plain text trong `localStorage`.
   - Các tính năng chưa nối backend (Reactions, Polls, Whiteboard, Host tools, Dialpad): Hiển thị nút ở trạng thái **Disabled** và gắn nhãn rõ ràng *"Not wired yet"*.
4. **Cổng kiểm tra Độ đồng nhất (Parity Gate)**:
   - Sử dụng Playwright spec kiểm tra so sánh tự động giữa file HTML mẫu và giao diện sản phẩm tại 3 độ phân giải: `390×844`, `820×1180`, và `1440×900`.
   - Kiểm tra computed style, bounding box ($\pm 4\text{ px}$), và pixelmatch ảnh chụp giao diện. Báo cáo lưu tại `docs/ui/parity/` và `docs/ui/parity.md`.

---

## 7. CƠ CHẾ ĐIỀU HÀNH PHÒNG HỌP & BẢO MẬT (MODERATION & CONTROL)

1. **Phân quyền Host & Co-host**:
   - Kiểm tra quyền hạn nghiêm ngặt ở phía Server (`openroom-app`) cho mọi hành động: Tắt tiếng (Mute), Mời ra khỏi phòng (Remove/Kick), Khóa phòng (Lock Room), Chuyển Host (Transfer Host).
2. **Chế độ Mute theo Phòng (`mute_mode` - ADR-0018)**:
   - `allow` (Mặc định): Thành viên bị Host tắt tiếng vẫn có thể tự bật mic lại (giống Zoom tiêu chuẩn).
   - `strict` (Nghiêm ngặt): Thành viên bị Host tắt tiếng sẽ bị vô hiệu hóa nút mic kèm giải thích rõ, không thể tự bật lại cho đến khi rời phòng và vào lại.
   - Ép buộc ở tầng Media Plane: SFU lập tức chặn chuyển tiếp gói tin audio RTP nếu người dùng đang ở trạng thái mute, ngăn chặn trường hợp client can thiệp bỏ qua lệnh mute.
3. **Cơ chế Xử lý Người bị Kick (Tombstone - ADR-0017)**:
   - Người bị Host kick sẽ bị ghi nhận tombstone theo SHA-256 hash của credential token.
   - Phiên media SFU bị hủy lập tức, socket bị ngắt kết nối.
   - Không thể kết nối lại vào phòng bằng cùng token đó kể cả sau khi server khởi động lại. Trong chế độ ẩn danh, xóa `sessionStorage` cho phép vào lại như khách mới; biện pháp ngăn chặn triệt để là Host khóa phòng hoặc đổi mật khẩu.
4. **Bảo vệ Cấu hình Test Clock**:
   - Biến môi trường dịch chuyển đồng hồ `OPENROOMD_TEST_CLOCK=1` (dùng cho test bộ đếm 30h) bắt buộc phải kiểm tra và in cảnh báo lớn khi chạy. Cấu hình production tuyệt đối không cho phép kích hoạt.

---

## 8. CÁC LỖI KỸ THUẬT ĐÃ PHÁT HIỆN & ĐIỀU CHỈNH (EVIDENCE LEDGER)

1. **Lỗi Âm thanh Im lặng (Audio Playback Missing)**:
   - *Hiện tượng*: Test thủ công trên phần cứng thật cho thấy hình ảnh chạy tốt nhưng không nghe thấy âm thanh.
   - *Nguyên nhân*: Server SFU vẫn forward gói tin Opus RTP bình thường, nhưng phía client TypeScript nhận track audio mà không gắn vào thẻ `<audio autoplay>` nào trong DOM.
   - *Khắc phục*: Tự động khởi tạo thẻ `<audio autoplay>` độc lập cho mỗi subscriber audio track. Bổ sung audio gate tự động đo lường `totalAudioEnergy > 0` và kiểm tra tăng mẫu âm thanh.
2. **Lỗi Tranh chấp Camera khi chạy 2 cửa sổ trên 1 máy**:
   - *Hiện tượng*: Mở 2 cửa sổ Chrome trên cùng 1 máy tính thì cửa sổ thứ 2 không bật được camera.
   - *Nguyên nhân*: Trình duyệt báo lỗi `NotReadableError` do phần cứng webcam bị cửa sổ thứ nhất chiếm độc quyền.
   - *Khắc phục*: Client bắt lỗi `NotReadableError`, hiển thị thông báo "No local capture", và cho phép tham gia phòng họp bình thường với tư cách người nghe/nhìn (receive-only).
3. **Lỗi Ghi đè Trạng thái Mute qua TLS (TLS-Only Mute Race)**:
   - *Hiện tượng*: Lệnh tắt tiếng của Host bị client tự bật lại sau ~150 ms khi chạy trên HTTPS/TLS.
   - *Nguyên nhân*: Client chạy luồng kết nối mất 150 ms, sau đó gửi lại trạng thái nội bộ `mic_muted=false`. Server phát lại trực tiếp trạng thái client khai thay vì trạng thái đã lưu trữ trong phòng.
   - *Khắc phục*: Server đọc lại trạng thái đã lưu (database truth) trước khi fan-out; client xem thông điệp từ server là mệnh lệnh tối cao và tự tắt track capture của chính mình.
4. **Lỗi Thư viện `qrcode_min.js` của Prototype**:
   - *Hiện tượng*: Thư viện mẫu chèn thêm byte BOM và byte rác khi mã hóa ký tự Unicode / Tiếng Việt có dấu, làm hỏng nội dung mã QR.
   - *Khắc phục*: Thay thế bằng thư viện chuẩn `qrcode-generator` có bản quyền MIT rõ ràng, bổ sung test giải mã ngược bằng `jsqr`.

---

## 9. QUY TRÌNH KIỂM CHỨNG & BÁO CÁO TRUNG THỰC (HONESTY RULES)

Mọi Agent khi thực hiện công việc trên repo này **BẮT BUỘC** phải tuân thủ kỷ luật báo cáo:

1. **Cổng kiểm tra Toàn vẹn (`scripts\gate.ps1`)**:
   - Chạy kiểm tra: `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` (chạy trên cả 2 chế độ `anonymous` và `accounts`), `cargo deny check`, `cargo audit`.
   - Kết quả xuất ra file `docs/perf/gate-latest.txt` ghi rõ commit HEAD, trạng thái cây git, thời gian chạy, mã thoát và số lượng test pass.
   - **Quy tắc bất biến**: Tuyệt đối không được báo cáo "PASS" hoặc "RC=0" nếu chưa thực sự chạy lệnh.
2. **Cấu trúc Báo cáo 3 Danh sách (Honesty Lists)**:
   - **(a) ĐÃ LÀM VÀ ĐÃ KIỂM CHỨNG (Verified)**: Kèm lệnh chạy cụ thể và kết quả đo lường thật.
   - **(b) ĐÃ LÀM NHƯNG CHƯA KIỂM CHỨNG / MOCK / MÔ PHỎNG (Unverified / Mock)**: Liệt kê rõ các thành phần mới dựng khung UI hoặc giả lập.
   - **(c) CHƯA LÀM / ĐANG BỊ CHẶN (Not Done / Blocked)**: Liệt kê rõ nguyên nhân bị chặn (ví dụ: test mạng LAN trên điện thoại bị chặn do WSL2 NAT).

---

## 10. LỘ TRÌNH & ĐẦU VIỆC ƯU TIÊN TIẾP THEO (NEXT STEPS)

1. **Hoàn thiện UI Parity Port**:
   - Đưa trọn vẹn styling của 4 file HTML prototype vào `web/src/styles/` và khớp cấu trúc DOM.
   - Chạy bộ kiểm thử so sánh độ đồng nhất `npm run parity` và xuất kết quả ảnh so sánh vào `docs/ui/parity/`.
2. **Cập nhật Cấu hình Capacity & Thời lượng** — **ĐÃ XONG** (ADR-0015/0020):
   - Cấu hình mặc định: phòng họp 20 người, thời lượng không giới hạn (`duration = 0`).
   - Gói lớn 100 người / 30 giờ (108000 s) vẫn được cấu hình và kiểm thử (openroomd.toml.example, unit test trong `crates/openroomd/src/main.rs`).
3. **Thực thi Load Test trên SFU đơn luồng** — **ĐÃ XONG** (spike S6):
   - 20 client tổng hợp, mỗi client nhận 19 stream theo layer policy: 0.24 core media thread, 144.6 Mbps, 31.7k pps, 0 mất gói; soak 30 phút ở 0.232 core phẳng, RSS 345 -> 349 MB.
   - Các mốc 30/40/60 người: 0.59 / 0.99 / 1.00 core; trần ~100k pps ở 40 người; 60 người rớt phiên.
   - Báo cáo đầy đủ: `docs/perf/s6-load.md`.
4. **Quyết định đường đi "frontend là Rust"** — **ĐÃ ĐO, CHỜ PHÊ DUYỆT** (spike S7, ADR-0021):
   - Rune (WebGPU canvas) bị loại: 2,49 MB gzip, WebKit trắng, a11y phải bridge, input/video vẫn là DOM.
   - Nếu chuyển: dùng **framework DOM-Rust**, ứng viên đạt trần là **Leptos CSR** (45 KB gzip, axe 0 lỗi); Dioxus vượt trần (200 KB).
   - Đây là quyết định riêng, **chưa port**; giữ TypeScript (ADR-0013) làm mặc định cho tới khi operator chốt.
