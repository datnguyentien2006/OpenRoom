# Vietnamese catalog review

Every user-visible string the shell can render, in Vietnamese: **330 keys**, the complete catalog and nothing else. Generated from `web/src/catalog.vi.ts` by `python scripts/gen-vi-review.py`; the English column is the same key from `catalog.en.ts` and is there only to say what the string is for, not to be reviewed.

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

## In the meeting (100)

| key | text |
|---|---|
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
| `room.reactionThumbsUp` | Ngón tay lên |
| `room.reactionClap` | Vỗ tay |
| `room.reactionHeart` | Tim |
| `room.reactionLaugh` | Cười |
| `room.reactionPickerTitle` | Gửi cảm xúc |
| `room.polls` | Bình chọn |
| `room.pen` | Bút · P |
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
| `room.shareStarting` | Đang bắt đầu chia sẻ… |
| `room.shareScreenStop` | Dừng chia sẻ |
| `room.shareStopping` | Đang dừng chia sẻ… |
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
| `room.nativeSize` | Kích thước gốc (1:1) |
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

## Other (181)

| key | text |
|---|---|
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
| `devices.quickTitle` | Âm thanh & hình ảnh |
| `devices.refresh` | Làm mới thiết bị |
| `devices.testFull` | Thử & cài đặt đầy đủ |
| `devices.noiseSuppression` | Khử tạp âm |
| `devices.echoCancellation` | Khử vọng |
| `devices.applyFailed` | Không đổi được thiết bị: {error} |
| `breakout.dock` | Phòng nhóm |
| `breakout.title` | Phòng nhóm |
| `breakout.roomCount` | Số phòng (2–10) |
| `breakout.mode` | Cách chia |
| `breakout.modeAuto` | Tự động |
| `breakout.modeManual` | Thủ công |
| `breakout.modeSelf` | Thành viên tự chọn |
| `breakout.duration` | Thời lượng (phút) |
| `breakout.countdown` | Đếm ngược khi đóng (giây) |
| `breakout.roomTitle` | Tên phòng {k} |
| `breakout.roomTitlePlaceholder` | Phòng {k} |
| `breakout.assignments` | Chia người tham gia |
| `breakout.assignHint` | Ai để ở phòng chính sẽ ở lại phòng chính. |
| `breakout.mainRoom` | Phòng chính |
| `breakout.open` | Mở các phòng nhóm |
| `breakout.opening` | Đang mở… |
| `breakout.openFailed` | Không mở được các phòng nhóm: {error} |
| `breakout.phaseOpen` | Đang mở |
| `breakout.phaseClosing` | Đang đóng |
| `breakout.remaining` | Còn {time} |
| `breakout.countdownLeft` | Đóng sau {time} |
| `breakout.join` | Vào |
| `breakout.joinRoom` | Vào phòng #{k} |
| `breakout.youAreHere` | Bạn đang ở đây |
| `breakout.movePerson` | Người tham gia |
| `breakout.moveRoom` | Tới |
| `breakout.moveGo` | Chuyển |
| `breakout.moveFailed` | Không chuyển được người đó: {error} |
| `breakout.announcePlaceholder` | Gửi tới mọi phòng… |
| `breakout.announceSend` | Phát thông báo |
| `breakout.announceSent` | Đã phát thông báo |
| `breakout.announceFailed` | Không phát được thông báo: {error} |
| `breakout.extend` | +5 phút |
| `breakout.extendFailed` | Không gia hạn được: {error} |
| `breakout.closeAll` | Đóng mọi phòng |
| `breakout.closeCountdown` | Đếm ngược (giây) |
| `breakout.closeFailed` | Không đóng được các phòng: {error} |
| `breakout.helpTitle` | Yêu cầu hỗ trợ |
| `breakout.askHelp` | Xin hỗ trợ |
| `breakout.helpCooldown` | Chờ {n}s |
| `breakout.helpSent` | Chủ trì đã được báo. |
| `breakout.helpFailed` | Không gửi được yêu cầu hỗ trợ: {error} |
| `breakout.returnMain` | Về phòng chính |
| `breakout.returnFailed` | Không về được phòng chính: {error} |
| `breakout.roomLabel` | Phòng {k} |
| `breakout.memberCount` | {n} người |
| `breakout.selfSelectNote` | Chọn một phòng để vào. |
| `breakout.hostYou` | Chủ trì |
| `breakout.moved` | Bạn đã chuyển tới phòng {room}. |
| `breakout.movedMain` | Bạn đã chuyển về phòng chính. |
| `breakout.movingTitle` | Đang chuyển phòng… |
| `breakout.movingBody` | Rời {from} và vào {to}. |
| `breakout.joinFailed` | Không vào được phòng ({reason}). Bạn đã về phòng chính. |
| `breakout.helpAlert` | {name} xin hỗ trợ ở phòng #{k} |
| `breakout.dismiss` | Bỏ qua |
| `breakout.noSession` | Chưa có phiên phòng nhóm nào. |
| `breakout.hostOnly` | Chỉ chủ trì quản lý phòng nhóm. |
| `breakout.invalidCount` | Hãy chọn 2 đến 10 phòng. |
| `breakout.invalidDuration` | Thời lượng ít nhất 10 giây. |
| `breakout.invalidTitle` | Tên phòng tối đa 64 byte và chỉ một dòng. |
| `breakout.invalidAnnouncement` | Thông báo từ 1 đến 300 byte và chỉ một dòng. |
| `wb.panel` | Bảng trắng |
| `wb.title` | Bảng trắng |
| `wb.controls` | Điều khiển bảng trắng |
| `wb.pages` | Các trang bảng trắng |
| `wb.prevPage` | Trang trước |
| `wb.nextPage` | Trang sau |
| `wb.addPage` | Thêm trang |
| `wb.page` | Trang {a} / {b} |
| `wb.allowDraw` | Cho phép người tham gia vẽ |
| `wb.tools` | Công cụ vẽ |
| `wb.pen` | Bút |
| `wb.highlighter` | Bút dạ quang |
| `wb.arrow` | Mũi tên |
| `wb.rect` | Hình chữ nhật |
| `wb.text` | Văn bản |
| `wb.laser` | Con trỏ laze |
| `wb.eraser` | Tẩy |
| `wb.colors` | Màu sắc |
| `wb.colorBlack` | Đen |
| `wb.colorRed` | Đỏ |
| `wb.colorOrange` | Cam |
| `wb.colorAmber` | Hổ phách |
| `wb.colorGreen` | Xanh lá |
| `wb.colorBlue` | Xanh dương |
| `wb.colorViolet` | Tím |
| `wb.colorPink` | Hồng |
| `wb.widths` | Độ đậm nét vẽ |
| `wb.thin` | Mảnh |
| `wb.medium` | Vừa |
| `wb.thick` | Đậm |
| `wb.undo` | Hoàn tác |
| `wb.redo` | Làm lại |
| `wb.clearMine` | Xoá phần của tôi |
| `pen.title` | Bút |
| `pen.drag` | Kéo bút |
| `pen.fold` | Thu gọn bút |
| `pen.colour.ink` | Mực |
| `pen.colour.silver` | Bạc |
| `pen.colour.red` | Đỏ |
| `pen.colour.blue` | Xanh dương |
| `pen.colour.green` | Xanh lá |
| `pen.colour.amber` | Hổ phách |
| `wb.clearPage` | Xoá trang |
| `wb.viewOnly` | Chỉ xem |
| `wb.exportPng` | Xuất PNG |
| `wb.textPlaceholder` | Nhập rồi nhấn Enter |
| `wb.drawDenied` | Bạn không được phép vẽ trên bảng này. |
| `file.attach` | Đính kèm tệp |
| `file.download` | Tải xuống |
| `file.cancel` | Huỷ |
| `file.saved` | Đã lưu |
| `file.withdraw` | Thu hồi |
| `file.dangerous` | Nguy hiểm |
| `file.senderLeft` | Người gửi đã rời đi |
| `file.withdrawn` | Đã thu hồi |
| `file.failed` | Thất bại |
| `file.progress` | {pct}% |
| `file.sending` | Đang gửi {pct}% |
| `file.sent` | Đã gửi |
| `file.cancelled` | Đã huỷ |
| `file.offered` | Đã đăng |
| `file.busy` | Đang tải quá nhiều tệp. Hãy hoàn tất hoặc huỷ một tệp trước. |
| `file.tooLarge` | Không gửi được tệp: phải từ 1 byte đến 50 MiB. |
| `theme.system` | Theo hệ thống |
| `theme.light` | Sáng |
| `theme.dark` | Tối |

---

## What is not in this table

- Nothing. `en` and `vi` hold the same 330 keys, and every string the shell renders is one of them: the only other literals in `web/src` are internal (SVG path data in `icons.ts`, DOM selectors, CSS class names, thrown diagnostics).

Regenerate with `python scripts/gen-vi-review.py`; `--check` exits non-zero if this file no longer matches the catalog.
