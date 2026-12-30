# Win10 Portable VM — Stealth Workstation

Bộ máy ảo **Windows 10 Pro 22H2 (tối ưu ReviOS 26.10)** dạng **Portable** chạy trực tiếp trên Windows 10/11 mà không cần cài đặt VMware hay VirtualBox. Giao diện điều khiển được viết bằng Rust native (`Win10-Stealth.exe`) có thanh công cụ, snapshot, clipboard 2 chiều và kéo thả file.

Điểm VMAware đạt được là 1/84, cái duy nhất không đạt được là virtual gpu.
---

## Tải về

- **Link tải trọn gói (`Win10-Portable-VM.zip`, ~10 GB):** [Tải từ Google Drive](https://drive.google.com/file/d/1CqfLciY5b0JK9tJeoFb_zuMV0vG0CWv9/view?usp=sharing)
- **Trang phát hành (Releases):** [v1.0.0](https://github.com/Section0167/Win10-Portable-VM/releases/tag/v1.0.0)

> Sau khi tải xong file nén, chỉ cần giải nén ra ổ đĩa còn trống tối thiểu **15 GB** (khuyên dùng ổ SSD) và chạy thẳng `Win10-Stealth.exe`.

---

## 1. Cấu hình & thông số nổi bật

| Hạng mục | Thông số |
|---|---|
| **Hệ điều hành** | Windows 10 Pro 22H2 (đã cập nhật bảo mật mới nhất, tối ưu theo ReviOS 26.10) |
| **Tốc độ khởi động** | ~12–15 giây vào thẳng Desktop (không cần nhập mật khẩu, tài khoản cục bộ `User`) |
| **Dung lượng gói** | ~10 GB (ổ đĩa ảo `256 GB` nén `qcow2 zstd`, trống >230 GB bên trong Windows) |
| **Cấu hình cấp phát** | `8 GB RAM`, `1 Core / 8 Threads`, màn hình khóa cứng `1920x1080` |
| **Hồ sơ phần cứng** | Acer Aspire A315-56 (`Intel Celeron 5205U`, `Micron DDR4`, SSD `KINGSTON OM8PGP4256Q-AA`, pin laptop ACPI) |
| **Âm thanh & Mic** | Hỗ trợ đầy đủ loa và micro mặc định của máy thật (`hda-duplex`) |
| **Camera ảo** | Hỗ trợ truyền luồng **OBS Virtual Camera** vào trong máy ảo chỉ bằng 1 nút bấm |
| **Mức độ ẩn ảo hóa** | Đã kiểm chứng **VMAware v2.8.2: `1/84` (`20%`, `Running on bare metal`, `VM brand: Unknown`)** |
| **Dữ liệu cá nhân** | Đã xóa sạch toàn bộ tài khoản Microsoft, lịch sử trình duyệt và dữ liệu cá nhân |

---

## 2. Yêu cầu hệ thống & Chuẩn bị BẮT BUỘC lần đầu

Máy tính chạy Windows 10 hoặc Windows 11 (64-bit) cần đáp ứng:
- **RAM trống:** tối thiểu `10 GB` (khuyến nghị máy có `16 GB RAM` trở lên vì máy ảo dùng `8 GB RAM`).
- **Ổ cứng trống:** tối thiểu `15–20 GB` (ưu tiên giải nén lên **ổ SSD** để máy khởi động nhanh ~12 giây).
- **CPU:** hỗ trợ ảo hóa phần cứng (**Intel VT-x** hoặc **AMD-V**) đã bật trong BIOS.

### Bật Windows Hypervisor Platform (chỉ cần làm 1 lần duy nhất)

Máy ảo sử dụng tăng tốc phần cứng **WHPX** có sẵn của Windows. Nếu máy bạn chưa bật tính năng này, máy ảo sẽ không khởi động được. Hãy bật theo **1 trong 2 cách** dưới đây:

**Cách 1 (Nhanh nhất — 1 dòng lệnh PowerShell Admin):**
1. Nhấn chuột phải vào nút **Start** -> chọn **Windows PowerShell (Admin)** hoặc **Terminal (Admin)**.
2. Dán lệnh sau và nhấn **Enter**:
   ```powershell
   Enable-WindowsOptionalFeature -Online -FeatureName HypervisorPlatform -All
   ```
3. Nhấn `Y` để **khởi động lại máy tính** sau khi cài xong.

**Cách 2 (Thao tác giao diện):**
1. Nhấn phím `Windows`, gõ **Turn Windows features on or off** và mở lên.
2. Cuộn xuống tìm và tích chọn **Windows Hypervisor Platform**.
3. Nhấn **OK** -> chờ Windows áp dụng xong rồi **Restart máy tính**.

---

## 3. Hướng dẫn giải nén & Mở máy

1. Giải nén toàn bộ file `Win10-Portable-VM.zip` vào một thư mục **không có dấu tiếng Việt** (ví dụ: `D:\Win10-Portable-VM`).
2. Cấu trúc thư mục chuẩn sau khi giải nén:
   ```text
   Win10-Portable-VM/
   ├── Win10-Stealth.exe       <-- Bấm đúp file này để mở máy ảo
   ├── machine.args            <-- Cấu hình phần cứng QEMU
   ├── Huong-dan-mo-rong.txt   <-- Hướng dẫn nhanh offline
   ├── data/                   <-- Ổ đĩa ảo Win10.qcow2 & biến UEFI
   ├── firmware/               <-- Firmware OVMF & bảng ACPI/SMBIOS
   └── runtime/                <-- QEMU runtime, keymaps, ffmpeg, công cụ đo mic
   ```
3. Bấm đúp vào **`Win10-Stealth.exe`** để khởi động.
4. Chờ khoảng **12–15 giây**, Windows 10 sẽ tự đăng nhập thẳng vào Desktop. Khi thanh trạng thái góc dưới bên trái hiện **`Bridge: OK`**, tính năng copy-paste 2 chiều và kéo thả file đã sẵn sàng.

> **Lưu ý:** Không mở đồng thời 2 cửa sổ `Win10-Stealth.exe` trên cùng một thư mục (file `Win10.qcow2` sẽ tự khóa để tránh hỏng dữ liệu).

---

## 4. Hướng dẫn thanh công cụ, phím tắt & tính năng

Giao diện `Win10-Stealth.exe` có đầy đủ thanh menu (`File`, `VM`, `Snapshot`, `View`, `Tools`, `Help`) và thanh công cụ phía trên:

| Nút bấm | Chức năng |
|---|---|
| **Shutdown / Power On** | Tắt sạch Windows qua tín hiệu nguồn ACPI (khuyên dùng) hoặc bật lại máy ảo |
| **Pause / Resume** | Tạm dừng / tiếp tục máy ảo tức thì |
| **Restart** | Khởi động lại cứng máy ảo (tránh bấm khi Windows đang cập nhật) |
| **Kill** | Ngắt nguồn khẩn cấp (chỉ dùng khi máy ảo bị treo hoàn toàn) |
| **+Snap** | Tạo điểm lưu trạng thái (**Snapshot**) ngay trong file `Win10.qcow2` trước khi cài thử phần mềm lạ |
| **Revert** | Khôi phục máy ảo về đúng thời điểm của Snapshot gần nhất |
| **Snaps** | Xem danh sách các Snapshot đang lưu (có thể xóa bớt trong menu `Snapshot -> Delete Last Snapshot`) |
| **Clip: ON / OFF** | Bật/tắt đồng bộ **Clipboard văn bản 2 chiều** giữa máy thật và máy ảo |
| **Send File** | Chọn file từ máy thật gửi thẳng ra Desktop máy ảo (tự kiểm tra toàn vẹn `SHA-256`) |
| **Ctrl+Alt+Del** | Gửi tổ hợp phím `Ctrl + Alt + Del` vào bên trong Windows 10 |
| **Shot** | Chụp nhanh màn hình máy ảo và lưu thành file `.png` ra Desktop máy thật |
| **OBS Cam** | Bật/tắt luồng **OBS Virtual Camera** truyền vào máy ảo |
| **Fit / 1:1** | Chuyển đổi chế độ co giãn vừa cửa sổ (`Fit`) và kích thước gốc `1920x1080` (`1:1`) |
| **Fullscreen** | Chế độ toàn màn hình (phím tắt **`F11`** hoặc **`Ctrl + Alt + Enter`** để vào/thoát) |
| **Log** | Xem log nội bộ của QEMU mà không cần hiện cửa sổ `cmd.exe` rườm rà |

### Cách dùng Clipboard 2 chiều & Kéo thả file
- **Copy / Paste chữ:** Khi nút **`Clip: ON`** sáng xanh và thanh trạng thái hiện **`Bridge: OK`**, cứ `Ctrl + C` ở máy thật rồi `Ctrl + V` ở máy ảo (và ngược lại) như bình thường.
- **Kéo thả file (Máy thật -> Máy ảo):** Kéo trực tiếp 1 hoặc nhiều file từ Windows Explorer của máy thật thả vào bất kỳ vị trí nào trên màn hình máy ảo. File sẽ tự động sao chép thẳng ra **Desktop của máy ảo**, đối chiếu khớp `SHA-256` và báo kết quả trên thanh trạng thái dưới cùng.

---

## 5. Phần mềm & Thư viện đã cài sẵn bên trong máy ảo

### Ngoài Desktop
- **Thorium (`156.0.8078.28`):** Trình duyệt nhân Chromium tối ưu tốc độ, đã gắn sẵn extension của **Prism Download Manager**.
- **Microsoft Edge:** Trình duyệt mặc định sạch, đã tắt tự đăng nhập và chạy ngầm.
- **VMAware (`v2.8.2`):** Bấm đúp để tự kiểm tra nhanh trạng thái ảo hóa (kết quả chuẩn `1/84 — Running on bare metal`).
- **Revision Tool (`2.15.2`):** Công cụ cấu hình nhanh các tinh chỉnh của ReviOS.

### Ứng dụng & Thư viện hệ thống
- **Prism Download Manager (`1.4.4`):** Trình tăng tốc tải file (tự chạy nền, đã kết nối sẵn với trình duyệt).
- **Bulk Crap Uninstaller (`6.3.0`):** Gỡ cài đặt phần mềm sạch tận gốc.
- **7-Zip (`24.09 x64`):** Nén/giải nén file.
- **Bộ thư viện đầy đủ:** Visual C++ Redistributable AIO `2005–2022` (x86/x64), DirectX End-User Runtime (June 2010), `.NET Desktop Runtime 8` (x64/x86), `.NET Desktop Runtime 9` (x64), Microsoft Edge WebView2 Runtime.

---

## 6. Xử lý lỗi thường gặp (FAQ)

- **Bấm mở `Win10-Stealth.exe` nhưng màn hình báo `VM Powered Off` hoặc không khởi động được:**
  - Chắc chắn bạn đã bật **Windows Hypervisor Platform** (xem Mục 2) và đã **khởi động lại máy thật**.
  - Kiểm tra trong BIOS xem đã bật **Intel Virtualization Technology (VT-x)** hoặc **AMD SVM Mode** chưa.
  - Bấm nút **Log** trên thanh công cụ để xem thông báo lỗi chi tiết từ QEMU.
- **Kéo thả file hoặc Copy/Paste chưa hoạt động ngay lúc vừa lên hình:**
  - Đợi khoảng 5–10 giây sau khi vào Desktop để dịch vụ cầu nối `AcerQuickSvc` tự kết nối. Khi thanh trạng thái góc dưới trái chuyển từ `Bridge: Wait` sang **`Bridge: OK`** là dùng được ngay.
- **Muốn giảm RAM máy ảo xuống `4 GB` (nếu máy thật chỉ có `8 GB RAM`):**
  - Mở file `machine.args` bằng Notepad, sửa dòng `8192` ngay dưới `-m` thành `4096` rồi lưu lại và mở lại `Win10-Stealth.exe`.
- **Cách tắt máy ảo chuẩn để không hỏng ổ đĩa:**
  - Luôn bấm **`Shutdown`** trên thanh công cụ (hoặc `Start -> Power -> Shut down` trong Windows) rồi chờ vài giây cho máy tắt hẳn trước khi đóng cửa sổ. Khi bạn bấm dấu `X` lúc máy đang chạy, cửa sổ sẽ hỏi chọn **Yes** để tự động tắt sạch trước khi thoát.

---

## 7. Cấu trúc mã nguồn & Tự biên dịch (Dành cho lập trình viên)

Repository này chứa toàn bộ mã nguồn Rust của 2 công cụ giao diện và cầu nối:
- `src/bin/win10_stealth.rs` — Ứng dụng giao diện quản lý máy ảo `Win10-Stealth.exe` (Win32 API thuần, VNC/RFB client, QMP client, TCP Bridge server, Windows Job Object chống tiến trình mồ côi).
- `src/bin/acer_quick_svc.rs` — Dịch vụ cầu nối siêu nhẹ chạy trong guest (`AcerQuickSvc.exe`) xử lý Clipboard 2 chiều và nhận file kéo thả qua TCP loopback `10.0.2.2:59891`.
- `src/vnc.rs`, `src/qmp.rs`, `src/proto.rs`, `src/win32.rs` — Các module giao thức RFB, QMP, framing/SHA-256 và Win32 FFI.
- `config/machine.args` — File cấu hình QEMU mẫu.

Biên dịch lại bằng Rust:
```powershell
cargo build --release
```
Hai file thực thi sẽ xuất tại `target\release\Win10-Stealth.exe` và `target\release\AcerQuickSvc.exe`.
