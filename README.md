# Tạp hóa Phúc Sơn Rust

Bản thử chuyển đổi ứng dụng quản lý hàng hóa, bán hàng và công nợ sang Rust, Tauri 2 và SQLite. Giao diện dùng React và Vite.

## Xem thử giao diện trên web

```powershell
cd fe
npm ci
npm run dev:web
```

Mở [http://127.0.0.1:5173/login](http://127.0.0.1:5173/login) và đăng nhập bằng `admin` / `123456`.
Trang Hàng hóa và Bán hàng đọc danh mục từ `be/data/web-catalog.json`. Các thao tác lưu dùng ứng dụng desktop.

## Chạy thử trên Windows

Cần Node.js, Rust MSVC, Visual Studio C++ Build Tools và WebView2.

```powershell
.\scripts\build-tauri.ps1
```

Bản debug hỗ trợ hồ sơ mẫu cô lập qua biến `PHUC_SON_TEST_DB`. Bản phát hành hiện là bản thử chuyển đổi. Cần nghiệm thu luồng nghiệp vụ và diễn tập nhập/phục hồi trước khi chuyển dữ liệu cửa hàng.

Tệp `be/data/catalog-initial.sqlite3` chứa danh mục khởi tạo. Để thử trên desktop, sao chép tệp rồi đặt `PHUC_SON_TEST_DB` thành đường dẫn tuyệt đối tới bản sao trước khi chạy ứng dụng debug. Danh mục được nạp khi tạo tài khoản đầu tiên.

Các migration SQL Flyway cũ chỉ phục vụ đối chiếu schema fixture. Bản Tauri chạy với SQLite.
