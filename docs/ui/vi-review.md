# Vietnamese catalog review

Every user-visible string the shell can render, in Vietnamese: **196 keys**, the complete catalog and nothing else. Generated from `web/src/catalog.vi.ts` by `python scripts/gen-vi-review.py`; the English column is the same key from `catalog.en.ts` and is there only to say what the string is for, not to be reviewed.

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

## Validation errors (7)

| key | text |
|---|---|
| `err.required` | Hãy điền các trường được đánh dấu. |
| `err.userIdPattern` | Mã người dùng chỉ gồm chữ thường, chữ số, dấu chấm, gạch ngang hoặc gạch dưới. |
| `err.userIdMin` | Mã người dùng có ít nhất 3 ký tự. |
| `err.passwordMin` | Mật khẩu có ít nhất 8 ký tự. |
| `err.nameRequired` | Hãy nhập tên của bạn trước. |
| `err.roomRequired` | Hãy nhập mã cuộc họp. |
| `err.joinAgain` | Tab này không còn phiếu vào cuộc họp đó. Hãy tham gia lại. |

## Pre-join (13)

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
| `prejoin.joining` | Đang tham gia… |
| `prejoin.join` | Tham gia ngay |
| `prejoin.joinReceiver` | Tham gia không camera |

## Connection status (4)

| key | text |
|---|---|
| `conn.connecting` | Đang kết nối |
| `conn.connected` | Đã kết nối |
| `conn.reconnecting` | Đang kết nối lại |
| `conn.closed` | Mất kết nối |

## In the meeting (95)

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
| `room.mutedByHost` | Bị chủ trì tắt tiếng |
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
| `room.elapsed` | Thời gian đã trôi qua {time} |
| `room.endsIn` | Kết thúc sau {time} |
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
| `room.speaking` | đang nói |
| `room.presenting` | đang chia sẻ |
| `room.lowerHand` | Hạ tay |
| `room.chatPlaceholder` | Tin nhắn… |
| `room.send` | Gửi |
| `room.chatEmpty` | Chưa có tin nhắn |
| `room.chatUnread` | Trò chuyện, {n} chưa đọc |
| `room.shareScreenStart` | Chia sẻ màn hình |
| `room.shareScreenStop` | Dừng chia sẻ |
| `room.shareUnsupported` | Trình duyệt này không hỗ trợ chia sẻ màn hình. |
| `room.sharingName` | {name} đang chia sẻ màn hình |
| `room.sharingYou` | Bạn đang chia sẻ màn hình |
| `room.shareBusySomeone` | Ai đó đang chia sẻ màn hình |
| `room.shareNotPermitted` | Chỉ chủ trì được chia sẻ màn hình trong cuộc họp này. |
| `room.shareFailed` | Không thể bắt đầu chia sẻ màn hình ({status}). |
| `room.stopShareFailed` | Không thể dừng chia sẻ màn hình ({status}). |
| `room.stopShareFailedNetwork` | Không báo được cho phòng là đã dừng chia sẻ: {error} |
| `room.screenCaptureCancelled` | Đã huỷ chia sẻ màn hình. |
| `room.screenTools` | Điều khiển xem màn hình |
| `room.fit` | Vừa khung |
| `room.actualSize` | 1:1 |
| `room.fullscreen` | Toàn màn hình |
| `room.exitFullscreen` | Thoát toàn màn hình |
| `room.screen` | Màn hình |
| `room.screenOf` | Màn hình của {name} |
| `room.sharePolicy` | Chia sẻ màn hình |
| `room.sharePolicyAll` | Mọi người đều có thể chia sẻ |
| `room.sharePolicyHostOnly` | Chỉ chủ trì |
| `room.stopPresenter` | Dừng chia sẻ màn hình của {name} |
| `room.shareEnded` | Đã kết thúc chia sẻ màn hình. |
| `room.shareStoppedByHost` | Chủ trì đã dừng chia sẻ màn hình. |
| `room.screenFailed` | Không thể bắt đầu chia sẻ màn hình: không có luồng màn hình. |
| `room.fullscreenFailed` | Không dùng được toàn màn hình ({error}). |
| `room.lockRoom` | Khóa cuộc họp |
| `room.unlockRoom` | Mở khóa cuộc họp |
| `room.locked` | đã khóa |
| `room.lockedAnnounce` | Cuộc họp đã khóa. Người mới không thể vào. |
| `room.unlockedAnnounce` | Cuộc họp đã mở khóa. |
| `room.muteMember` | Tắt micrô của {name} |
| `room.releaseMember` | Cho {name} nói |
| `room.removeMember` | Đưa {name} ra khỏi cuộc họp |
| `room.removeTitle` | Đưa {name} ra khỏi cuộc họp? |
| `room.removeBody` | Họ sẽ trở về màn hình chính và được biết rằng chủ trì đã đưa họ ra. |
| `room.removeConfirm` | Đưa ra |
| `room.makeCohost` | Cho {name} làm đồng chủ trì |
| `room.revokeCohost` | Thu hồi đồng chủ trì của {name} |
| `room.makeHost` | Trao quyền chủ trì cho {name} |
| `room.actionRefused` | Máy chủ đã từ chối hành động đó ({status}). |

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

## Other (52)

| key | text |
|---|---|
| `welcome.eyebrow` | Không cần tài khoản |
| `welcome.title` | Tạo hoặc tham gia cuộc họp |
| `welcome.subtitle` | Chủ trì tự chọn mã cuộc họp và mật khẩu (không bắt buộc). Khách chỉ cần mã — hoặc mở liên kết mời. |
| `welcome.name` | Tên của bạn |
| `welcome.namePlaceholder` | Tên người khác sẽ thấy |
| `welcome.roomId` | Mã cuộc họp |
| `welcome.roomIdPlaceholder` | ví dụ Rust-Sync#2026 |
| `welcome.passcode` | Mật khẩu phòng |
| `welcome.passcodePlaceholder` | không bắt buộc |
| `welcome.roomIdHint` | {min}–{max} ký tự. Mọi ký tự in được — chữ, số, ký hiệu — nhưng không có dấu cách hay ký tự vô hình. |
| `welcome.random` | Mã ngẫu nhiên |
| `welcome.generate` | Tạo mật khẩu |
| `welcome.showPass` | Hiện |
| `welcome.hidePass` | Ẩn |
| `welcome.create.title` | Bắt đầu cuộc họp |
| `welcome.create.note` | Bạn trở thành chủ trì. Mã do bạn chọn; mật khẩu là không bắt buộc. |
| `welcome.create.button` | Tạo và chia sẻ |
| `welcome.join.title` | Tham gia cuộc họp |
| `welcome.join.note` | Nhập mã cuộc họp bạn được cấp, hoặc mở liên kết mời. |
| `welcome.join.button` | Tham gia |
| `share.eyebrow` | Phòng đã sẵn sàng |
| `share.title` | Chia sẻ cuộc họp |
| `share.subtitle` | Gửi liên kết hoặc đưa mã QR. Mật khẩu (nếu có) nằm trong liên kết và không bao giờ tới máy chủ. |
| `share.unreachable` | Trang này đang mở ở địa chỉ chỉ máy tính này truy cập được, nên liên kết mời sẽ không mở được trên thiết bị khác. Hãy dùng địa chỉ mạng LAN. |
| `share.creds.title` | Thông tin phòng |
| `share.roomId` | Mã cuộc họp |
| `share.passcode` | Mật khẩu phòng |
| `share.link` | Liên kết mời |
| `share.linkNote` | Phần sau dấu # chỉ trình duyệt đọc: nó không tới máy chủ, nhật ký hay referrer. |
| `share.host` | Chủ trì: |
| `share.enter` | Vào cuộc họp |
| `share.done` | Xong |
| `share.copy` | Sao chép |
| `share.showPass` | Hiện |
| `share.hidePass` | Ẩn |
| `share.copyDenied` | Không sao chép tự động được. Giá trị đang hiện trên màn hình — hãy chọn và sao chép. |
| `share.qr.title` | Mã QR |
| `share.qr.alt` | Mã QR chứa liên kết mời |
| `share.qr.note` | Quét mã này sẽ mở cuộc họp với mã và mật khẩu đã điền sẵn. |
| `share.qr.warn` | Ai nhìn thấy mã này đều có thể vào. Chỉ chia sẻ với người bạn tin tưởng. |
| `share.qr.download` | Tải PNG |
| `share.qr.print` | In |
| `invite.title` | Mời mọi người |
| `invite.copy` | Sao chép liên kết |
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

- Nothing. `en` and `vi` hold the same 196 keys, and every string the shell renders is one of them: the only other literals in `web/src` are internal (SVG path data in `icons.ts`, DOM selectors, CSS class names, thrown diagnostics).

Regenerate with `python scripts/gen-vi-review.py`; `--check` exits non-zero if this file no longer matches the catalog.
