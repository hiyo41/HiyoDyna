# HiyoDyna

[English](README.md) | **Tiếng Việt**

[![CI](https://github.com/hiyo41/HiyoDyna/actions/workflows/ci.yml/badge.svg)](https://github.com/hiyo41/HiyoDyna/actions/workflows/ci.yml)

Một overlay kiểu Dynamic Island viết bằng Rust native cho Windows, với đồng hồ trực tiếp, điều khiển media và lời bài hát đồng bộ.

Website: [hiyo41.github.io/HiyoDyna](https://hiyo41.github.io/HiyoDyna/)

## Tính năng

- Capsule mở rộng sau một lúc rê chuột và thu lại sau một khoảng ngắn với hiệu ứng lò xo, nhịp khung hình bám theo tần số quét màn hình (60–240 Hz) với tốc độ khung hình tùy chỉnh (theo màn hình, không giới hạn, hoặc FPS cố định bất kỳ)
- Đồng hồ trực tiếp với định dạng 24 hoặc 12 giờ, giây nhỏ hơn, chỉ báo màu nhấn, thứ và ngày, vai lõm sát mép màn hình, góc dưới bo tròn, bóng mềm và quầng sáng khi rê chuột
- Win32 native và render phần mềm với typography Inter đi kèm; không dùng webview, HTML hay JavaScript
- Trình phát với ảnh bìa, chọn nguồn, tua và lời bài hát đồng bộ từ AMLL TTML DB, LRCLIB và NetEase
- Lời bài hát thu gọn với quầng sáng lấy từ ảnh bìa, cùng cửa sổ Cài đặt và Tìm lời bài hát
- Menu nhanh trên Island và khay hệ thống, ba màu nhấn pastel, ghim trái/giữa/phải, khoảng cách trên tùy chọn và chuyển đổi trực tiếp giữa tiếng Anh và tiếng Việt
- Phím tắt Ctrl+Alt+D tùy chỉnh để làm mờ và nhấp xuyên qua, tự thu lại khi có toàn màn hình, tùy chọn khởi động cùng Windows và cài đặt tại `%APPDATA%\HiyoDyna\settings.ini`
- Cập nhật trong app qua kênh **Bản thử nghiệm** (Build) và **Bản ổn định** (Stable) với xác minh SHA-256 và chữ ký phát hành, cùng Windows UI Automation và điều hướng bàn phím

## Yêu cầu

- Windows 10 hoặc 11; tích hợp media cần Windows 10 phiên bản 1809 trở lên
- Rust stable hỗ trợ edition 2024 khi build từ mã nguồn

## Cài đặt

### Cài đặt từ bản phát hành

1. Tải `HiyoDyna.exe` từ [trang Releases](https://github.com/hiyo41/HiyoDyna/releases).
2. Chuyển nó vào một thư mục cố định.
3. Chạy `HiyoDyna.exe`.

Không cần installer hay quyền admin. Chỉ hỗ trợ Windows 10/11 x64. Cài đặt nằm ở `%APPDATA%\HiyoDyna\settings.ini`.

### Cài đặt từ mã nguồn

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\setup.ps1
```

Bản cài theo người dùng nằm ở `%LOCALAPPDATA%\Programs\HiyoDyna`. Thiết lập tạo shortcut Desktop và Start Menu, mục gỡ cài đặt và bật khởi động cùng Windows. Dùng `-NoAutostart` để bỏ qua khởi động cùng Windows.

Trình cài này build checkout cục bộ và cần Rust. Bản tải từ Releases chạy executable đóng gói sẵn và cập nhật qua bộ cập nhật trong app.

## Sử dụng

### Đồng hồ và trình phát

Đặt chuột lên capsule một lúc để mở bảng đồng hồ. Cuộn xuống/lên hoặc dùng hai chấm tròn ở giữa bên phải để chuyển giữa đồng hồ và trình phát; chấm của trang đang mở sáng hơn. Di chuyển chuột ra ngoài, Island thu lại sau một khoảng ngắn; kéo thanh tua màu trắng xem trước vị trí ngay, giữ Island mở và gửi lệnh tua cuối khi thả.

Phát nhạc trên Spotify desktop hoặc ứng dụng khác có phát Windows media session. HiyoDyna tự ưu tiên Spotify khi có phiên của ứng dụng này; lựa chọn nguồn thủ công được giữ đến khi nguồn đó biến mất. Không cần đăng nhập Spotify.

Island khởi đầu ở Đồng hồ và tự chuyển sang trình phát khi có lời bài hát đồng bộ dùng được, cho đến khi bạn chọn trang thủ công. Thu gọn và Escape giữ nguyên lựa chọn đó. Sau mười giây liên tục không phát nhạc, Island quay về Đồng hồ; phát lại sớm hơn sẽ hủy bộ đếm.

### Lời bài hát

Lời bài hát đến từ [AMLL TTML DB](https://github.com/amll-dev/amll-ttml-db), [LRCLIB](https://lrclib.net) và [NetEase](https://music.163.com) công khai miễn phí, kèm ghi công người đóng góp khi có. Không cần tài khoản hay API key. Lời bài hát phải có mốc thời gian thực: ưu tiên thời gian theo từ, dự phòng theo dòng. Văn bản không có thời gian sẽ không được áp dụng; bản thu không lời hiển thị trạng thái. Độ phủ và tính khả dụng của dịch vụ có thể thay đổi. Timeline media không hỗ trợ sẽ tắt theo dõi đồng bộ; các nút điều khiển phát vẫn hoạt động.

Cuộn trên vùng lời bài hát, dùng Ctrl+cuộn hoặc nhấn Lên/Xuống để duyệt lời; các dòng đang hiển thị vẫn giữ đánh dấu phát trực tiếp. Chọn **Theo dõi lời đang phát** để theo dõi lại, hoặc nhấp một dòng có thời gian để tua khi được hỗ trợ. Cuộn chuột ngoài vùng lời bài hát sẽ chuyển trang đồng hồ/trình phát. Nhấp tên nguồn để mở danh sách phiên có thể cuộn. Độ lệch thời gian và chế độ nằm trong Cài đặt.

Lời bài hát thu gọn mặc định được bật và có thể đổi trong Cài đặt. Khi tắt hoặc không có lời đồng bộ phù hợp, chế độ thu gọn hiển thị đồng hồ với biểu tượng nguồn đang phát. Capsule thu gọn hiển thị dòng lời đang phát có mốc thời gian và tự điều chỉnh chiều rộng theo văn bản, quay về đồng hồ khi không có dữ liệu thời gian. Trước khi câu tiếp theo bắt đầu, nó hiển thị lời sắp hát bằng màu dịu hơn, vẫn giữ biểu tượng nốt nhạc và quầng sáng lấy từ ảnh bìa. Trong ba giây cuối, lời và nốt nhạc dao động độ sáng nhẹ khi đang phát; tạm dừng sẽ dừng hiệu ứng, còn capsule vẫn giữ nguyên. Đồng hồ đếm ngược căn theo đường cơ sở của chữ chỉ xuất hiện khi thời gian chờ dài hơn ba giây. Lời bài hát thu gọn hiển thị trọn câu không dùng dấu ba chấm; capsule mở rộng trong giới hạn chiều rộng màn hình và giảm cỡ chữ khi cần để vừa. Chỉ báo tạm dừng chỉ bám theo trạng thái phát trong những khoảng chờ dài trước câu sắp tới; lời đã hát xong giữ nguyên vị trí cuối.

Bộ nhớ đệm lời bài hát nằm ở `%LOCALAPPDATA%\HiyoDyna\lyrics`, giới hạn 128 mục. Kết quả khớp thành công hết hạn sau bảy ngày; kết quả không khớp sau năm phút. **Xóa bộ nhớ đệm lời bài hát** chỉ xóa bộ nhớ đệm này. Cách hiển thị lấy cảm hứng từ [Spicy Lyrics](https://github.com/Spikerko/spicy-lyrics); HiyoDyna không phụ thuộc Spicetify hay dịch vụ đồng hành nào.

### Tìm lời bài hát

Chọn **Tìm lời bài hát** ở chân trình phát hoặc **Tìm lời bài hát…** trong menu nhanh của Island để tìm bằng tên bài hát và nghệ sĩ có thể chỉnh sửa. Cửa sổ có phần đầu hiển thị bài đang phát, thẻ tìm kiếm, các hàng kết quả có thể cuộn và chân cửa sổ cố định chứa trạng thái cùng nút thao tác. Kết quả có nhãn nhà cung cấp, thời lượng và nhãn thời gian: **Theo từ**, **Theo dòng** hoặc **Chưa rõ** trước khi tải. Các trạng thái ban đầu, đang tìm, đã chọn kết quả, trống, lỗi nhà cung cấp/mạng và không có phiên phát đích giúp làm rõ thao tác tiếp theo. Kết quả đã biết là không có thời gian được lọc bỏ; bản ghi tải về phải có lời đồng bộ theo thời gian hoặc được xác định là không lời mới được áp dụng. Chọn bản ghi rồi chọn **Dùng lời bài hát đã chọn**; cửa sổ đóng ngay khi lựa chọn được xếp hàng. Lựa chọn giữ hiệu lực đến khi đổi bài hoặc làm mới lời; đổi truy vấn hoặc bài hát sẽ hủy yêu cầu cũ. Tìm kiếm chạy nền, không chặn điều khiển phát nhạc. Lựa chọn thủ công chỉ áp dụng cho phiên phát hiện tại và không được lưu vào bộ nhớ đệm ghép lời tự động.

### Cài đặt, phím tắt và toàn màn hình

Nhấp chuột phải lên Island hoặc biểu tượng khay để chọn **Đồng hồ**, **Trình phát nhạc**, **Tiếp tục theo dõi lời đang phát**, **Tìm lời bài hát…**, **Làm mờ và nhấp xuyên qua**, **Cài đặt…** hoặc **Thoát**. Khi nhấp xuyên qua đang bật, mục tương ứng đổi thành **Khôi phục tương tác với Island**. Mở Cài đặt từ menu này hoặc biểu tượng bánh răng trên Island mở rộng để chỉnh chuyển động, độ nảy, bóng, màu nhấn, định dạng giờ, giây, vị trí neo, lời bài hát, ngôn ngữ, khởi động và cập nhật.

Cài đặt mở trong cửa sổ riêng: thanh danh mục bên trái có ô tìm kiếm, với các trang Giao diện, Chuyển động, Đồng hồ & vị trí, Nhạc & lời, Ứng dụng và Giới thiệu, cùng các thẻ nhóm cho từng điều khiển. Có thể di chuyển, đổi kích thước, thu nhỏ và để cửa sổ mở khi dùng ứng dụng khác; thay đổi có hiệu lực ngay, và ô tìm kiếm lọc trang cùng mục theo tên. Tab/Shift+Tab chuyển tiêu điểm và Enter/Space kích hoạt điều khiển đang được chọn.

Cài đặt cho phép ghim trái, giữa hoặc phải và thêm khoảng cách 8 hoặc 16 px dưới mép trên. Ctrl+Alt+D là phím tắt mặc định để tạm làm mờ và nhấp xuyên qua; có thể ghi và áp dụng tổ hợp khác trong Cài đặt. Xung đột phím tắt sẽ giữ nguyên phím tắt trước đó và hiển thị giải thích. Dùng mục **Khôi phục tương tác với Island** trong menu khay nếu phím tắt không khả dụng. Ứng dụng toàn màn hình phủ lên màn hình của Island sẽ tự thu và làm mờ Island; khi thoát toàn màn hình, Island hiện lại với trang đã chọn và tùy chọn nhấp xuyên qua được giữ nguyên. Cửa sổ được phóng to thông thường vẫn giữ Island hiển thị. Đồng hồ mặc định dùng 24 giờ và cũng hỗ trợ 12 giờ. Cài đặt cũng có **Theo hệ thống**, **English** hoặc **Tiếng Việt**, áp dụng ngay cho các cửa sổ đang mở.

### Hỗ trợ tiếp cận

Island cung cấp các điều khiển có tên và thanh tua qua Windows UI Automation. Các nút Tìm kiếm, Dùng lời bài hát đã chọn và Hủy cùng các hàng kết quả của Tìm lời bài hát cũng được cung cấp theo cách tương tự. Khi được điều hướng bằng công cụ hỗ trợ tiếp cận, Tab di chuyển giữa các điều khiển, Enter/Space kích hoạt, Page Up/Down chuyển trang, Lên/Xuống duyệt lời bài hát hoặc nguồn, Trái/Phải tua năm giây khi được hỗ trợ và Escape quay về capsule.

## Tự cập nhật

HiyoDyna tự cập nhật từ GitHub. App kiểm tra lúc khởi động và mỗi 30 phút. Chọn kênh cập nhật hoặc dùng **Kiểm tra bản cập nhật** trong Cài đặt. Kiểm tra thủ công chạy ngoài luồng giao diện, chỉ báo bản phát hành và chỉ mở trang phát hành khi được yêu cầu. Thao tác này không tải, cài đặt hay thay thế app, trong khi kiểm tra tự động vẫn tải và áp dụng bản mới.

- **Bản thử nghiệm** (Build) theo bản pre-release từ `main` (`pre-N`).
- **Bản ổn định** (Stable) theo bản chính thức; trước khi có bản chính thức đầu tiên, kênh này dùng pre-release mới nhất.
- Bản tải được xác minh SHA-256 và chữ ký phát hành trước khi đưa vào hàng chờ và áp dụng; bản tải không có chữ ký hợp lệ sẽ bị từ chối.
- Nhật ký: `%LOCALAPPDATA%\HiyoDyna\auto-update.log`

Bộ cập nhật chạy trong HiyoDyna. Chỉ một tiến trình phụ ngắn hạn được tạo khi thay executable; không có tiến trình theo dõi thường trú và không có shortcut trong thư mục Startup cho việc cập nhật.

## Gỡ cài đặt

### Gỡ bản phát hành

Tắt **Khởi động cùng Windows** trong Cài đặt, thoát HiyoDyna và xóa `HiyoDyna.exe`. Xóa luôn `%APPDATA%\HiyoDyna` nếu muốn xóa cài đặt.

### Gỡ bản cài từ mã nguồn

Dùng **Settings > Apps** của Windows hoặc chạy:

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$env:LOCALAPPDATA\Programs\HiyoDyna\uninstall.ps1"
```

Thêm `-KeepSettings` để giữ `%APPDATA%\HiyoDyna` và `%LOCALAPPDATA%\HiyoDyna`.

## Build

```powershell
cargo build --release
```

Tệp thực thi được ghi vào `target\release\hiyodyna.exe`.

## Phát hành

Tải bản dựng từ [trang Releases](https://github.com/hiyo41/HiyoDyna/releases). Mỗi bản phát hành có executable thô cùng SHA-256 và chữ ký cho bộ cập nhật trong app, cùng một file zip gồm executable, hai bản README, giấy phép và giấy phép font Inter (`OFL.txt`).

Bản pre-release là bản thử nghiệm từ `main` và cấp cho kênh **Bản thử nghiệm**. Bản chính thức cấp cho kênh **Bản ổn định** và có changelog đầy đủ.

Gặp lỗi? [Mở issue](https://github.com/hiyo41/HiyoDyna/issues).

## Phát triển

Chạy từ mã nguồn:

```powershell
cargo run --release
```

Chạy kiểm tra trước khi commit:

```powershell
.\scripts\check.ps1
```

CI chạy các kiểm tra Rust và kiểm tra chính sách workflow trên `windows-latest`, cùng kiểm tra test, type check, build của site trên Ubuntu.

## Nhật ký gỡ lỗi

`%LOCALAPPDATA%\HiyoDyna\debug.log` ghi lại các dòng có dấu thời gian và mức độ (thời gian render, đầu vào, vòng đời cửa sổ, lỗi và backtrace khi panic) để gửi báo cáo lỗi. Các dòng được xóa đường dẫn thư mục cá nhân và tên người dùng, và tệp bị giới hạn 16 MiB với 3 thế hệ xoay vòng (`.1`–`.3`). Cài đặt → Giới thiệu cũng có nút sao chép khối chẩn đoán: thông tin hệ thống cộng với các lỗi của phiên chạy này kèm số lần và vị trí nguồn.

Độ chi tiết được điều khiển bằng `HIYODYNA_LOG_LEVEL` (`error|warn|info|debug|trace|off`, hoặc bộ lọc theo hạng mục như `render=trace,media=warn`) hoặc các tùy chọn dòng lệnh tương đương `--log-level=…`, `--debug`, `--trace`, `--log-stderr`, `--log-file=<path>` và `--log-max-mb=<n>`. Mặc định là `info` (bản phát hành) và `debug` (bản dựng gỡ lỗi).

## Đóng góp

Mọi đóng góp đều được hoan nghênh. Xem [CONTRIBUTING.md](CONTRIBUTING.md).

## Giấy phép

GNU Affero General Public License v3.0 — xem [LICENSE](LICENSE).

Font Inter đi kèm theo SIL Open Font License; xem [assets/fonts/OFL.txt](assets/fonts/OFL.txt).
