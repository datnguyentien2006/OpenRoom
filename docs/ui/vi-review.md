# Vietnamese catalog review

Every user-visible string the shell can render, in Vietnamese: **114 keys**, the complete catalog and nothing else. Generated from `web/src/catalog.vi.ts` by `python scripts/gen-vi-review.py`; the English column is the same key from `catalog.en.ts` and is there only to say what the string is for, not to be reviewed.

`{n}`, `{name}` and similar braces are runtime substitutions and are replaced before the string reaches the screen. Review the Vietnamese around them.

## Application (1)

| key | text |
|---|---|
| `app.skip` | Bỏ qua tới nội dung |

## Navigation (3)

| key | text |
|---|---|
| `nav.theme` | Chuyển giao diện sáng hoặc tối |
| `nav.language` | Ngôn ngữ |
| `nav.settings` | Cài đặt |

## Sign-in and registration (10)

| key | text |
|---|---|
| `auth.title` | Chào mừng trở lại |
| `auth.subtitle` | Đăng nhập, hoặc tạo tài khoản trên máy chủ này. |
| `auth.user` | Mã người dùng |
| `auth.userHint` | Chữ thường, chữ số, dấu chấm, gạch ngang hoặc gạch dưới; 3–32 ký tự. |
| `auth.name` | Tên hiển thị |
| `auth.namePlaceholder` | không bắt buộc |
| `auth.pass` | Mật khẩu |
| `auth.passHint` | Ít nhất 8 ký tự. |
| `auth.signin` | Đăng nhập |
| `auth.register` | Tạo tài khoản |

## Validation errors (5)

| key | text |
|---|---|
| `err.required` | Hãy điền các trường được đánh dấu. |
| `err.userIdPattern` | Mã người dùng chỉ gồm chữ thường, chữ số, dấu chấm, gạch ngang hoặc gạch dưới. |
| `err.userIdMin` | Mã người dùng có ít nhất 3 ký tự. |
| `err.nameTooLong` | Tên hiển thị quá dài (tối đa 32 ký tự). |
| `err.passwordMin` | Mật khẩu có ít nhất 8 ký tự. |

## Home (16)

| key | text |
|---|---|
| `home.welcome` | Đã đăng nhập với tên |
| `home.subtitle` | Bắt đầu cuộc họp, hoặc tham gia bằng mã. |
| `home.create.title` | Bắt đầu cuộc họp |
| `home.create.note` | Bạn trở thành chủ trì. Mật khẩu là không bắt buộc. |
| `home.passcode` | Mật khẩu phòng |
| `home.passcodePlaceholder` | không bắt buộc |
| `home.create.button` | Bắt đầu |
| `home.join.title` | Tham gia cuộc họp |
| `home.join.note` | Dán mã cuộc họp bạn được cung cấp. |
| `home.roomId` | Mã cuộc họp |
| `home.roomIdPlaceholder` | ví dụ 1a2b-3c4d |
| `home.joinPasscode` | Mật khẩu phòng |
| `home.join.button` | Tham gia |
| `home.rooms.title` | Cuộc họp của bạn |
| `home.rooms.note` | Danh sách này sẽ lấy từ máy chủ; điểm cuối chưa nằm trong phạm vi lần này. |
| `home.rooms.empty` | Không có cuộc họp nào để hiển thị. |

## Pre-join (12)

| key | text |
|---|---|
| `prejoin.title` | Sẵn sàng tham gia? |
| `prejoin.note` | Bản xem trước camera chỉ ở trên thiết bị này cho tới khi bạn tham gia. Bạn có thể tắt micrô hoặc camera trước khi vào. |
| `prejoin.roomLabel` | Cuộc họp |
| `prejoin.devices` | Trước khi tham gia |
| `prejoin.mic` | Bật/tắt micrô |
| `prejoin.camera` | Bật/tắt camera |
| `prejoin.micDevice` | Micrô |
| `prejoin.camDevice` | Camera |
| `prejoin.cameraOff` | Camera đang tắt |
| `prejoin.starting` | Đang khởi động camera… |
| `prejoin.join` | Tham gia ngay |
| `prejoin.joinReceiver` | Tham gia không camera |

## Connection status (4)

| key | text |
|---|---|
| `conn.connecting` | Đang kết nối |
| `conn.connected` | Đã kết nối |
| `conn.reconnecting` | Đang kết nối lại |
| `conn.closed` | Mất kết nối |

## In the meeting (44)

| key | text |
|---|---|
| `room.layout` | Chuyển giữa dạng lưới và dạng người nói |
| `room.layoutGallery` | Dạng lưới |
| `room.layoutSpeaker` | Dạng người nói |
| `room.copyLink` | Sao chép đường liên kết |
| `room.copied` | Đã sao chép liên kết |
| `room.stage` | Các ô video cuộc họp |
| `room.controls` | Điều khiển cuộc họp |
| `room.mic` | Tắt tiếng |
| `room.micOff` | Bật tiếng |
| `room.cam` | Tắt video |
| `room.camOff` | Bật video |
| `room.share` | Chia sẻ |
| `room.chat` | Trò chuyện |
| `room.people` | Người tham gia |
| `room.more` | Thêm |
| `room.leave` | Rời |
| `room.leaveTitle` | Rời cuộc họp này? |
| `room.leaveBody` | Camera và micrô sẽ được giải phóng và bạn trở về màn hình chính. |
| `room.leaveConfirm` | Rời |
| `room.empty.title` | Chỉ có bạn ở đây |
| `room.empty.body` | Chia sẻ mã cuộc họp để mời người khác. |
| `room.count` | {n} người trong phòng |
| `room.countOne` | 1 người trong phòng |
| `room.you` | bạn |
| `room.role.host` | chủ trì |
| `room.role.cohost` | đồng chủ trì |
| `room.role.guest` | khách |
| `room.captureFailed` | Không lấy được micrô/camera ({error}) — bạn vẫn có thể xem và nghe người khác. |
| `room.playbackBlocked` | Phát âm thanh bị chặn: {error} |
| `room.socketClosed` | Kết nối tới máy chủ đã đóng. |
| `room.ended` | Cuộc họp này đã kết thúc. |
| `room.removedByHost` | Chủ trì đã đưa bạn ra khỏi cuộc họp. |
| `room.expiring` | Cuộc họp sẽ kết thúc sau {minutes} phút. |
| `room.raiseHand` | Giơ tay |
| `room.reactions` | Cảm xúc |
| `room.polls` | Bình chọn |
| `room.whiteboard` | Bảng trắng |
| `room.hostTools` | Công cụ chủ trì |
| `room.dialpad` | Bàn phím quay số |
| `room.invite` | Mời |
| `room.notWiredBody` | Điều khiển này có trong bố cục nhưng máy chủ chưa hỗ trợ hành vi. |
| `room.muted` | micrô đang tắt |
| `room.camOffFlag` | camera đang tắt |
| `room.handRaised` | đã giơ tay |

## Settings (11)

| key | text |
|---|---|
| `settings.title` | Cài đặt |
| `settings.subtitle` | Chỉ trên thiết bị này. Không thay đổi máy chủ. |
| `settings.theme` | Giao diện |
| `settings.theme.note` | Sáng, tối, hoặc theo hệ thống. |
| `settings.language` | Ngôn ngữ |
| `settings.language.note` | Áp dụng cho trình duyệt này. |
| `settings.mic` | Micrô |
| `settings.mic.note` | Thiết bị thu âm ưu tiên. |
| `settings.camera` | Camera |
| `settings.camera.note` | Thiết bị thu hình ưu tiên. |
| `settings.about` | Giới thiệu |

## Other (8)

| key | text |
|---|---|
| `common.notWired` | chưa kết nối |
| `common.back` | Quay lại |
| `common.close` | Đóng |
| `common.cancel` | Huỷ |
| `common.defaultDevice` | Mặc định của hệ thống |
| `theme.system` | Theo hệ thống |
| `theme.light` | Sáng |
| `theme.dark` | Tối |

---

## What is not in this table

- Nothing. `en` and `vi` hold the same 114 keys, and every string the shell renders is one of them: the only other literals in `web/src` are internal (SVG path data in `icons.ts`, DOM selectors, CSS class names, thrown diagnostics).

Regenerate with `python scripts/gen-vi-review.py`; `--check` exits non-zero if this file no longer matches the catalog.
