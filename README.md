# Tạp hóa Phúc Sơn Rust

Bản thử chuyển đổi ứng dụng quản lý hàng hóa, bán hàng và công nợ sang Rust, Tauri 2 và SQLite. Giao diện dùng React và Vite.

## Chạy thử trên Windows

Cần Node.js, Rust MSVC, Visual Studio C++ Build Tools và WebView2.

```powershell
.\scripts\build-tauri.ps1
```

Bản debug hỗ trợ hồ sơ mẫu cô lập qua biến `PHUC_SON_TEST_DB`. Bản phát hành hiện là bản thử chuyển đổi. Cần nghiệm thu luồng nghiệp vụ và diễn tập nhập/phục hồi trước khi chuyển dữ liệu cửa hàng.

Các migration SQL Flyway cũ chỉ phục vụ đối chiếu schema fixture. Bản Tauri chạy với SQLite.
