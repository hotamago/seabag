# Seabag

Nén và giải nén trong GNOME, không vòng vèo. [English](README.md)

![Một tệp nén mở trong Seabag, giao diện sáng và tối](docs/images/browser.png)

- **Giải nén ngay tại chỗ**: bấm đúp là tệp nén bung ra ngay bên cạnh, kết quả được chọn sẵn trong Tệp. Không cửa sổ,
  không phải chọn thư mục. Luôn ra một thư mục gọn, không vung vãi hàng trăm tệp.
- **Nén cũng nhanh như vậy**: chuột phải, *Nén thành “photos.zip”*, xong. *Nén…* có đủ phần còn lại: định dạng, mức nén,
  mật khẩu, giấu tên tệp, chia nhiều phần, mỗi mục một tệp nén, mẫu tên cần bỏ qua.
- **Xem bên trong**: duyệt, tìm, mở hay kéo ra từng tệp; thêm, đổi tên, xoá tệp trong zip, 7z và tar.
- **Dùng hết các nhân**: nhanh hơn `zip` và `unzip` nhiều lần, ngang hoặc hơn các công cụ còn lại.
- **Cẩn thận với tệp lạ**: tệp nén được đọc trong một tiến trình riêng, không có mạng, chỉ ghi được vào thư mục đích.
  Đường dẫn trỏ ra ngoài, liên kết gài bẫy và bom nén đều bị chặn.
- **Đọc được tệp nén cũ**: tự nhận tên tệp mã hoá Shift-JIS, GBK, Windows-1258…, hoặc chọn bảng mã từ trình đơn.
- **Có cả dòng lệnh**: `seabag x`, `seabag c`…, kèm gợi ý lệnh và trang man.

## Cài đặt

Tải `.deb` ở trang [phát hành](https://github.com/hotamago/seabag/releases) (Ubuntu 26.04 trở lên):

```sh
sudo apt install ./seabag_*_amd64.deb
nautilus -q        # Tệp nạp trình đơn mới khi mở lại
```

Sau đó mở Seabag, vào *Tuỳ chọn*, bấm **Mở mọi tệp nén bằng Seabag**. Tệp RAR cần gói `7zip-rar`, `apt` cài kèm sẵn.

Từ mã nguồn, cần Rust và các gói ghi trong [CONTRIBUTING.md](CONTRIBUTING.md):

```sh
git clone https://github.com/hotamago/seabag && cd seabag
scripts/install.sh --default
```

Gỡ bằng `scripts/uninstall.sh`.

## Định dạng

| | |
|---|---|
| **Nén, giải nén và sửa** | zip, 7z, tar, tar.zst, tar.xz, tar.gz, tar.bz2, tar.lz4 |
| **Giải nén** | rar, iso, cab, deb, rpm, wim, dmg, squashfs, cpio, lha, arj, xar, vhd, apk, tar.lz, tệp đơn `.gz` `.xz` `.zst`… và những gì 7-Zip cùng libarchive đọc được |
| **Nhiều phần** | `.001`, `.z01`, `.part1.rar`, `.r00`: mở phần nào cũng được, các phần khác tự tìm |
| **Mã hoá** | AES-256 cho zip và 7z, giấu tên tệp với 7z, ZipCrypto cho phần mềm cũ |
| **Mã kiểm tra** | CRC-32, MD5, SHA-1, SHA-256, SHA-512, BLAKE3 |

## Nén

![Tạo tệp nén](docs/images/compress.png)

Hộp thoại mở ra với lựa chọn hợp cho đa số: zip, mức thường, một tên chưa dùng ngay cạnh các tệp. Bấm Enter là xong.
ZIP mở được ở mọi nơi, 7Z nhỏ nhất, TAR.ZST nhanh nhất và giữ quyền tệp của Linux.

## Tốc độ

2,2 GB mã nguồn và thư viện trong 57.818 tệp, 20 luồng, trung vị của ba lần chạy:

|  | Nén | công cụ khác | Cỡ | công cụ khác | Giải nén | công cụ khác |
|---|--:|---|--:|--:|--:|---|
| zip | **2.4 s** | `zip` 35 s, `7z` 41 s | 490 MB | 486, 474 MB | **0.9 s** | `unzip` 8.7 s, `7z` 6.1 s |
| 7z | **54 s** | `7z` 53 s | 254 MB | 255 MB | **1.8 s** | `7z` 3.0 s |
| tar.zst | **1.0 s** | `tar`, `zstd -T0` 1.0 s | 405 MB | 425 MB | **1.4 s** | `tar` 1.6 s |
| tar.xz | **38 s** | `tar`, `xz -T0` 39 s | 277 MB | 303 MB | **1.5 s** | `tar` 1.7 s |
| tar.gz | **1.7 s** | `tar` 32 s | 459 MB | 454 MB | **2.3 s** | `tar` 3.8 s |
| tar.bz2 | **9.8 s** | `tar` 99 s | 370 MB | 375 MB | **14 s** | `tar` 29 s |

Thời gian tính cả ghi vào bộ đệm đĩa. Các công cụ khác chạy với tuỳ chọn mặc định, zstd và xz dùng mọi luồng.
`scripts/bench.py THƯ_MỤC` đo trên tệp của chính bạn.

## Dòng lệnh

```sh
seabag x photos.zip                       # giải nén tại đây, vào một thư mục
seabag x backup.tar.zst -o /tmp --only backup/etc
seabag c photos.7z photos/ --encrypt --encrypt-names --split 100M
seabag c src.tar.zst src/ -x node_modules -x "*.tmp" -l high
seabag l photos.zip                       # liệt kê; --json cho script
seabag a photos.zip new.jpg               # thêm; còn có delete, rename, mkdir
seabag t photos.zip                       # kiểm tra
seabag hash photos.zip -a sha256 -a blake3
```

## Bên trong

Seabag dựa vào [7-Zip](https://www.7-zip.org) và [libarchive](https://www.libarchive.org) để đọc các định dạng, rồi thêm
phần xung quanh: hộp cát, ghi tệp an toàn, chạy song song và ứng dụng. Chi tiết ở
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md), phần bảo vệ ở [SECURITY.md](SECURITY.md).

Giấy phép MIT. 7-Zip và libarchive là bản cài sẵn từ bản phân phối, theo giấy phép riêng của chúng.
