use std::env;
use std::fs;
use std::path::PathBuf;

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const RT_VERSION: u16 = 16;
const RT_MANIFEST: u16 = 24;
const LANG_EN_US: u16 = 0x0409;

// Memory flags matching rc.exe defaults (moveable + pure, plus discardable for icons).
const FLAGS_ICON: u16 = 0x1030;
const FLAGS_DATA: u16 = 0x0030;

const ICON_SIZES: &[u32] = &[16, 20, 24, 32, 40, 48, 64, 256];

const MANIFEST_XML: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
    </application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
      <longPathAware xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">true</longPathAware>
    </windowsSettings>
  </application>
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
</assembly>
"#;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR not set by Cargo"));
    let version = env::var("CARGO_PKG_VERSION").expect("CARGO_PKG_VERSION not set by Cargo");

    let res = build_res(&version);
    let res_path = out_dir.join("sift.res");
    fs::write(&res_path, &res).expect("failed to write Windows resource file");

    // Suppress the linker's default manifest so RT_MANIFEST id 1 is the only manifest.
    println!("cargo:rustc-link-arg-bins=/MANIFEST:NO");
    println!("cargo:rustc-link-arg-bins={}", res_path.display());
}

fn build_res(pkg_version: &str) -> Vec<u8> {
    let mut res = Vec::new();
    // 32-bit .res files start with an empty 32-byte header record as a format marker.
    push_res_entry(&mut res, 0, 0, 0, 0, &[]);

    let mut group_entries = Vec::with_capacity(ICON_SIZES.len());
    for (idx, &size) in ICON_SIZES.iter().enumerate() {
        let id = (idx + 1) as u16;
        let rgba = render_icon(size);
        let data = if size >= 256 {
            encode_png(size, &rgba)
        } else {
            encode_ico_bmp(size, &rgba)
        };
        push_res_entry(&mut res, RT_ICON, id, FLAGS_ICON, LANG_EN_US, &data);
        group_entries.push((size, id, data.len() as u32));
    }

    let group_icon = build_group_icon(&group_entries);
    push_res_entry(&mut res, RT_GROUP_ICON, 1, FLAGS_ICON, LANG_EN_US, &group_icon);

    let version_info = build_version_info(pkg_version);
    push_res_entry(&mut res, RT_VERSION, 1, FLAGS_DATA, LANG_EN_US, &version_info);

    push_res_entry(
        &mut res,
        RT_MANIFEST,
        1,
        FLAGS_DATA,
        LANG_EN_US,
        MANIFEST_XML.as_bytes(),
    );

    res
}

fn push_res_entry(
    out: &mut Vec<u8>,
    res_type: u16,
    res_id: u16,
    mem_flags: u16,
    lang_id: u16,
    data: &[u8],
) {
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&0x20u32.to_le_bytes());
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&res_type.to_le_bytes());
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&res_id.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
    out.extend_from_slice(&mem_flags.to_le_bytes());
    out.extend_from_slice(&lang_id.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // Version
    out.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
    out.extend_from_slice(data);
    pad4(out);
}

fn render_icon(size: u32) -> Vec<u8> {
    let ss: u32 = if size <= 64 { 8 } else { 4 };
    let scale = size as f64 / 20.0;
    let cx = size as f64 * 0.5;

    // Snap bars to whole pixels at small sizes so horizontal edges stay crisp.
    let (bar_h, bars): (f64, [(f64, f64); 3]) = match size {
        16 => (2.0, [(4.0, 8.0), (7.0, 6.0), (10.0, 4.0)]),
        20 => (2.0, [(5.0, 10.0), (9.0, 6.0), (13.0, 4.0)]),
        _ => (
            1.7 * scale,
            [
                (5.6 * scale, 10.5 * scale),
                (9.3 * scale, 7.0 * scale),
                (13.0 * scale, 3.5 * scale),
            ],
        ),
    };
    let bar_r = bar_h * 0.5;

    let mut rgba = Vec::with_capacity((size * size * 4) as usize);
    let total_samples = (ss * ss) as f64;
    let inv_ss = 1.0 / ss as f64;

    for py in 0..size {
        for px in 0..size {
            let mut r_sum = 0.0;
            let mut g_sum = 0.0;
            let mut b_sum = 0.0;
            let mut cov = 0.0;

            for sy in 0..ss {
                let y = py as f64 + (sy as f64 + 0.5) * inv_ss;
                let gy = y / scale;
                let t = (gy / 20.0).clamp(0.0, 1.0);
                // Vertical gradient from #2965FF (top) to #0041EB (bottom).
                let bg_r = 41.0 * (1.0 - t);
                let bg_g = 101.0 + (65.0 - 101.0) * t;
                let bg_b = 255.0 + (235.0 - 255.0) * t;
                let sq_dy = ((gy - 10.0).abs() - 4.5).max(0.0);

                for sx in 0..ss {
                    let x = px as f64 + (sx as f64 + 0.5) * inv_ss;
                    let gx = x / scale;
                    let sq_dx = ((gx - 10.0).abs() - 4.5).max(0.0);
                    if sq_dx * sq_dx + sq_dy * sq_dy > 5.5 * 5.5 {
                        continue;
                    }

                    cov += 1.0;
                    let mut in_bar = false;
                    for &(top, width) in &bars {
                        let half_span = ((width - bar_h) * 0.5).max(0.0);
                        let dx = ((x - cx).abs() - half_span).max(0.0);
                        let dy = y - (top + bar_r);
                        if dx * dx + dy * dy <= bar_r * bar_r {
                            in_bar = true;
                            break;
                        }
                    }

                    if in_bar {
                        r_sum += 255.0;
                        g_sum += 255.0;
                        b_sum += 255.0;
                    } else {
                        r_sum += bg_r;
                        g_sum += bg_g;
                        b_sum += bg_b;
                    }
                }
            }

            // Divide by coverage rather than total samples to keep straight alpha without dark edges.
            if cov > 0.0 {
                rgba.push((r_sum / cov).round().clamp(0.0, 255.0) as u8);
                rgba.push((g_sum / cov).round().clamp(0.0, 255.0) as u8);
                rgba.push((b_sum / cov).round().clamp(0.0, 255.0) as u8);
                rgba.push((cov / total_samples * 255.0).round().clamp(0.0, 255.0) as u8);
            } else {
                rgba.extend_from_slice(&[0, 0, 0, 0]);
            }
        }
    }

    rgba
}

fn encode_ico_bmp(size: u32, rgba: &[u8]) -> Vec<u8> {
    let xor_bytes = size * size * 4;
    let and_stride = (size + 31) / 32 * 4;
    let and_bytes = and_stride * size;
    let mut out = Vec::with_capacity(40 + (xor_bytes + and_bytes) as usize);

    // BITMAPINFOHEADER; icon DIBs double biHeight to include the trailing AND mask.
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(size as i32).to_le_bytes());
    out.extend_from_slice(&((size * 2) as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(xor_bytes + and_bytes).to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());

    let row_bytes = (size * 4) as usize;
    for y in (0..size as usize).rev() {
        let row = &rgba[y * row_bytes..(y + 1) * row_bytes];
        for px in row.chunks_exact(4) {
            out.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
        }
    }

    // All-zero AND mask; Windows uses the 32-bit alpha channel directly.
    out.resize(out.len() + and_bytes as usize, 0);
    out
}

fn encode_png(size: u32, rgba: &[u8]) -> Vec<u8> {
    let row_bytes = (size * 4) as usize;
    let mut raw = Vec::with_capacity(size as usize * (1 + row_bytes));
    for y in 0..size as usize {
        raw.push(0); // Filter type 0 (None)
        raw.extend_from_slice(&rgba[y * row_bytes..(y + 1) * row_bytes]);
    }

    // Zlib stream using uncompressed stored deflate blocks so no compressor is needed.
    let mut zlib = Vec::with_capacity(raw.len() + 64);
    zlib.extend_from_slice(&[0x78, 0x01]);
    let mut offset = 0;
    while offset < raw.len() {
        let end = (offset + 65_535).min(raw.len());
        let chunk = &raw[offset..end];
        let is_last = end == raw.len();
        let len = chunk.len() as u16;
        zlib.push(if is_last { 0x01 } else { 0x00 });
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(chunk);
        offset = end;
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&size.to_be_bytes());
    ihdr.extend_from_slice(&size.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA

    let mut png = Vec::with_capacity(zlib.len() + 64);
    png.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);
    push_png_chunk(&mut png, b"IHDR", &ihdr);
    push_png_chunk(&mut png, b"IDAT", &zlib);
    push_png_chunk(&mut png, b"IEND", &[]);
    png
}

fn push_png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc = crc32_update(0xFFFF_FFFF, kind);
    crc = crc32_update(crc, data);
    out.extend_from_slice(&(!crc).to_be_bytes());
}

fn crc32_update(mut crc: u32, data: &[u8]) -> u32 {
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    crc
}

fn adler32(data: &[u8]) -> u32 {
    let mut s1 = 1u32;
    let mut s2 = 0u32;
    for &b in data {
        s1 = (s1 + b as u32) % 65_521;
        s2 = (s2 + s1) % 65_521;
    }
    (s2 << 16) | s1
}

fn build_group_icon(entries: &[(u32, u16, u32)]) -> Vec<u8> {
    let mut out = Vec::with_capacity(6 + entries.len() * 14);
    out.extend_from_slice(&0u16.to_le_bytes()); // Reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // Type = icon
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    for &(size, id, bytes_in_res) in entries {
        let dim = if size >= 256 { 0u8 } else { size as u8 };
        out.push(dim);
        out.push(dim);
        out.push(0); // ColorCount
        out.push(0); // Reserved
        out.extend_from_slice(&1u16.to_le_bytes()); // Planes
        out.extend_from_slice(&32u16.to_le_bytes()); // BitCount
        out.extend_from_slice(&bytes_in_res.to_le_bytes());
        out.extend_from_slice(&id.to_le_bytes());
    }
    out
}

fn build_version_info(pkg_version: &str) -> Vec<u8> {
    let (maj, min, pat) = parse_semver(pkg_version);
    let ver_str = format!("{maj}.{min}.{pat}.0");
    let strings = [
        ("FileDescription", "Sift"),
        ("ProductName", "Sift"),
        ("InternalName", "Sift"),
        ("OriginalFilename", "Sift.exe"),
        ("FileVersion", ver_str.as_str()),
        ("ProductVersion", ver_str.as_str()),
    ];

    let mut out = Vec::new();
    write_ver_block(&mut out, "VS_VERSION_INFO", 52, 0, |buf| {
        let ms = ((maj as u32) << 16) | (min as u32);
        let ls = (pat as u32) << 16;
        // VS_FIXEDFILEINFO
        for word in [
            0xFEEF_04BDu32, // dwSignature
            0x0001_0000,    // dwStrucVersion
            ms,             // dwFileVersionMS
            ls,             // dwFileVersionLS
            ms,             // dwProductVersionMS
            ls,             // dwProductVersionLS
            0x0000_003F,    // dwFileFlagsMask
            0,              // dwFileFlags
            0x0004_0004,    // dwFileOS (VOS_NT_WINDOWS32)
            0x0000_0001,    // dwFileType (VFT_APP)
            0,              // dwFileSubtype
            0,              // dwFileDateMS
            0,              // dwFileDateLS
        ] {
            buf.extend_from_slice(&word.to_le_bytes());
        }

        write_ver_block(buf, "StringFileInfo", 0, 1, |buf| {
            write_ver_block(buf, "040904B0", 0, 1, |buf| {
                for &(key, val) in &strings {
                    pad4(buf);
                    // String blocks count wValueLength in UTF-16 code units including NUL.
                    let val_units = (val.encode_utf16().count() + 1) as u16;
                    write_ver_block(buf, key, val_units, 1, |buf| push_utf16z(buf, val));
                }
            });
        });

        pad4(buf);
        write_ver_block(buf, "VarFileInfo", 0, 1, |buf| {
            write_ver_block(buf, "Translation", 4, 0, |buf| {
                buf.extend_from_slice(&LANG_EN_US.to_le_bytes());
                buf.extend_from_slice(&0x04B0u16.to_le_bytes());
            });
        });
    });
    out
}

fn write_ver_block<F: FnOnce(&mut Vec<u8>)>(
    out: &mut Vec<u8>,
    key: &str,
    value_len: u16,
    w_type: u16,
    body: F,
) {
    let start = out.len();
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&value_len.to_le_bytes());
    out.extend_from_slice(&w_type.to_le_bytes());
    push_utf16z(out, key);
    pad4(out);
    body(out);
    let total = u16::try_from(out.len() - start).expect("version info block exceeded u16");
    out[start..start + 2].copy_from_slice(&total.to_le_bytes());
}

fn parse_semver(version: &str) -> (u16, u16, u16) {
    let mut parts = version
        .split(['-', '+'])
        .next()
        .unwrap_or("")
        .split('.')
        .map(|p| p.parse::<u16>().unwrap_or(0));
    (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    )
}

fn push_utf16z(out: &mut Vec<u8>, s: &str) {
    for unit in s.encode_utf16() {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out.extend_from_slice(&0u16.to_le_bytes());
}

fn pad4(buf: &mut Vec<u8>) {
    while buf.len() % 4 != 0 {
        buf.push(0);
    }
}
