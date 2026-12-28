//! Linux integration tests for `rf-archive`: ZIP, tar (plain / gz / zst), 7z, RAR fixtures,
//! ISO 9660 images, Unicode filenames, symlink skipping, zip-slip rejection, and Linux
//! case-sensitive path handling.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use rf_archive::{CompressOptions, Format, Options, compress, compress_with, extract, extract_with, list, list_with};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("rf-archive-linux-{tag}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn make_unicode_tree(root: &Path) {
    let base = root.join("Arşiv_Proje");
    fs::create_dir_all(base.join("Çiçek_Şehir/日本語フォルダ")).unwrap();
    fs::write(base.join("README.md"), b"rustyfiles linux archive test\n").unwrap();
    fs::write(base.join("Çiçek_Şehir/Özel_İçerik.txt"), "Merhaba Dünya — üğşçöı\n".as_bytes()).unwrap();
    fs::write(base.join("Çiçek_Şehir/日本語フォルダ/ファイル_🚀.bin"), vec![0x5Au8; 64 * 1024]).unwrap();
    // Case-distinct files in the same directory on Linux.
    fs::write(base.join("CaseFile.txt"), b"upper\n").unwrap();
    fs::write(base.join("casefile.txt"), b"lower\n").unwrap();
}

#[test]
fn roundtrip_zip_tar_and_7z_unicode_on_linux() {
    for (format, filename) in [
        (Format::Zip, "bundle.zip"),
        (Format::Tar, "bundle.tar"),
        (Format::TarGz, "bundle.tar.gz"),
        (Format::TarZst, "bundle.tar.zst"),
        (Format::SevenZ, "bundle.7z"),
    ] {
        let scratch = Scratch::new(format.extension());
        let src = scratch.path().join("src");
        make_unicode_tree(&src);

        let archive = scratch.path().join(filename);
        let cs = compress(&[src.join("Arşiv_Proje")], &archive, format, 5, &mut |_| {}, &|| false).unwrap();
        assert_eq!(cs.files, 5, "{filename}");
        assert!(archive.is_file(), "{filename} not written");

        let entries = list(&archive).unwrap();
        assert!(
            entries.iter().any(|e| e.path.ends_with("日本語フォルダ/ファイル_🚀.bin")),
            "missing Unicode file in {filename}: {entries:?}"
        );

        let dest = scratch.path().join("out");
        let es = extract(&archive, &dest, &mut |_| {}, &|| false).unwrap();
        assert_eq!(es.files, 5, "{filename}");

        assert_eq!(
            fs::read(dest.join("Arşiv_Proje/Çiçek_Şehir/Özel_İçerik.txt")).unwrap(),
            "Merhaba Dünya — üğşçöı\n".as_bytes()
        );
        assert_eq!(
            fs::read(dest.join("Arşiv_Proje/Çiçek_Şehir/日本語フォルダ/ファイル_🚀.bin")).unwrap(),
            vec![0x5Au8; 64 * 1024]
        );
        // Both case-distinct files must survive cleanly on Linux.
        assert_eq!(fs::read(dest.join("Arşiv_Proje/CaseFile.txt")).unwrap(), b"upper\n");
        assert_eq!(fs::read(dest.join("Arşiv_Proje/casefile.txt")).unwrap(), b"lower\n");
    }
}

#[test]
fn zip_slip_and_backslash_traversal_rejected() {
    // Craft a ZIP containing unsafe traversal entries.
    let scratch = Scratch::new("zipslip");
    for bad_entry in ["../escape.txt", "sub/../../escape.txt", r"sub\..\..\escape.txt", "/tmp/abs_escape.txt"] {
        let zip_path = scratch.path().join("evil.zip");
        {
            let file = File::create(&zip_path).unwrap();
            let mut zw = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file(bad_entry, opts).unwrap();
            zw.write_all(b"pwned").unwrap();
            zw.finish().unwrap();
        }
        let dest = scratch.path().join("extract_zip");
        fs::create_dir_all(&dest).unwrap();
        let err = extract(&zip_path, &dest, &mut |_| {}, &|| false).unwrap_err();
        assert!(!err.to_string().is_empty(), "expected rejection for {bad_entry}");
        assert!(!scratch.path().join("escape.txt").exists(), "zip-slip wrote outside dest for {bad_entry}");
        assert!(!dest.join("escape.txt").exists());
        let _ = fs::remove_file(&zip_path);
        let _ = fs::remove_dir_all(&dest);
    }

    // Craft a tar containing a path-traversal member (`tar` crate builder validates by default,
    // so patch raw path field + header checksum).
    let tar_path = scratch.path().join("evil.tar");
    {
        let mut hdr = tar::Header::new_ustar();
        hdr.set_size(4);
        hdr.set_mode(0o644);
        let mut raw = hdr.as_mut_bytes().to_owned();
        let bad = b"../evil_tar.txt";
        raw[..bad.len()].copy_from_slice(bad);
        raw[bad.len()] = 0;
        // Zero out checksum bytes 148..156 with spaces and recompute unsigned byte sum.
        raw[148..156].fill(b' ');
        let sum: u32 = raw.iter().map(|&b| b as u32).sum();
        let cksum = format!("{sum:06o}\0 ");
        raw[148..156].copy_from_slice(cksum.as_bytes());
        let mut f = File::create(&tar_path).unwrap();
        f.write_all(&raw).unwrap();
        let mut data = [0u8; 512];
        data[..4].copy_from_slice(b"evil");
        f.write_all(&data).unwrap();
        f.write_all(&[0u8; 1024]).unwrap();
    }
    let tar_dest = scratch.path().join("extract_tar");
    fs::create_dir_all(&tar_dest).unwrap();
    assert!(extract(&tar_path, &tar_dest, &mut |_| {}, &|| false).is_err());
    assert!(!scratch.path().join("evil_tar.txt").exists());
}

#[cfg(unix)]
#[test]
fn tar_symlinks_are_skipped_safely() {
    let scratch = Scratch::new("symlink");
    let tar_path = scratch.path().join("links.tar");
    {
        let file = File::create(&tar_path).unwrap();
        let mut tb = tar::Builder::new(file);

        let mut f_hdr = tar::Header::new_gnu();
        let payload = b"safe content";
        f_hdr.set_size(payload.len() as u64);
        f_hdr.set_mode(0o644);
        tb.append_data(&mut f_hdr, "safe.txt", &payload[..]).unwrap();

        let mut l_hdr = tar::Header::new_gnu();
        l_hdr.set_entry_type(tar::EntryType::Symlink);
        l_hdr.set_size(0);
        l_hdr.set_mode(0o777);
        tb.append_link(&mut l_hdr, "escape_link", "/etc/passwd").unwrap();

        tb.finish().unwrap();
    }

    let dest = scratch.path().join("out");
    let stats = extract(&tar_path, &dest, &mut |_| {}, &|| false).unwrap();
    assert_eq!(stats.files, 1);
    assert_eq!(stats.skipped, 1);
    assert_eq!(fs::read(dest.join("safe.txt")).unwrap(), b"safe content");
    assert!(fs::symlink_metadata(dest.join("escape_link")).is_err());
}

#[test]
fn rar_and_iso_fixtures_list_and_extract_on_linux() {
    // RAR encrypted fixture.
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let enc_rar = manifest_dir.join("tests/data/rar4-enc.rar");
    assert!(enc_rar.is_file());
    let opts = Options { password: Some("parola ✓ 123".into()), ..Default::default() };
    let entries = list_with(&enc_rar, &opts).unwrap();
    assert!(!entries.is_empty());

    let rar_scratch = Scratch::new("rar");
    let rar_out = rar_scratch.path().join("enc");
    let stats = extract_with(&enc_rar, &rar_out, &opts, &mut |_| {}, &|| false).unwrap();
    assert!(stats.files >= 1);

    // Multi-volume RAR fixture.
    let vol_rar = manifest_dir.join("tests/data/volumes/vol.part1.rar");
    assert!(vol_rar.is_file());
    let vol_out = rar_scratch.path().join("vol");
    let vol_stats = extract(&vol_rar, &vol_out, &mut |_| {}, &|| false).unwrap();
    assert!(vol_stats.files >= 1);

    // Generated ISO 9660 image with Joliet + Rock Ridge.
    use hadris_fs::{Content, Node, Tree};
    use hadris_iso::{IsoId, IsoOptions};
    let iso_path = rar_scratch.path().join("linux-test.iso");
    let mut tree = Tree::new();
    tree.insert("docs/Selam_Dünya.txt", Node::file(Content::bytes("iso utf8 data"))).unwrap();
    tree.insert("empty_dir", Node::dir()).unwrap();
    let iso_opts = IsoOptions::default().with_id(IsoId::Volume, "LINUXTEST").with_joliet().with_rock_ridge();
    let iso_file = File::options().read(true).write(true).create(true).truncate(true).open(&iso_path).unwrap();
    hadris_iso::sync::write(hadris_storage::host::FileDevice::new(iso_file).unwrap(), &tree, &iso_opts).unwrap();

    let iso_entries = list(&iso_path).unwrap();
    assert!(iso_entries.iter().any(|e| e.path == "docs/Selam_Dünya.txt"), "{iso_entries:?}");
    let iso_out = rar_scratch.path().join("iso_out");
    let iso_stats = extract(&iso_path, &iso_out, &mut |_| {}, &|| false).unwrap();
    assert_eq!(iso_stats.files, 1);
    assert_eq!(fs::read(iso_out.join("docs/Selam_Dünya.txt")).unwrap(), b"iso utf8 data");
}

#[test]
fn compress_does_not_skip_case_distinct_sibling_on_linux() {
    let scratch = Scratch::new("case-skip");
    let src_dir = scratch.path().join("folder");
    fs::create_dir_all(&src_dir).unwrap();
    fs::write(src_dir.join("Sibling.zip"), b"keep me").unwrap();

    // Target path inside same folder is `sibling.zip` (lowercase 's'); on Linux `Sibling.zip`
    // is a distinct file and must still be archived rather than self-skipped.
    let dest = src_dir.join("sibling.zip");
    let stats = compress_with(&[src_dir.clone()], &dest, Format::Zip, 3, &CompressOptions::default(), &mut |_| {}, &|| false)
        .unwrap();
    assert_eq!(stats.files, 1);
    let listed = list(&stats.path).unwrap();
    assert!(listed.iter().any(|e| e.path.ends_with("Sibling.zip")), "{listed:?}");
}
