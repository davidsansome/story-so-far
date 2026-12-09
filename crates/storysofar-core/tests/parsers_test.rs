use std::io::Write;
use std::path::Path;
use storysofar_core::parsers::kfx::ION_BVM;
use storysofar_core::parsers::{parse_ebook, ParseError};
use tempfile::TempDir;
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

fn enc_varuint(mut n: u64) -> Vec<u8> {
    let mut parts = vec![(n & 0x7F) as u8];
    n >>= 7;
    while n > 0 {
        parts.push((n & 0x7F) as u8);
        n >>= 7;
    }
    parts.reverse();
    if let Some(last) = parts.last_mut() {
        *last |= 0x80;
    }
    parts
}

fn enc_tlv(tid: u8, payload: &[u8]) -> Vec<u8> {
    let ln = payload.len();
    let mut out = Vec::new();
    if ln < 14 {
        out.push((tid << 4) | (ln as u8));
    } else {
        out.push((tid << 4) | 0xE);
        out.extend_from_slice(&enc_varuint(ln as u64));
    }
    out.extend_from_slice(payload);
    out
}

fn enc_int(n: u64) -> Vec<u8> {
    if n == 0 {
        return vec![0x20];
    }
    let bytes = n.to_be_bytes();
    let first_nz = bytes.iter().position(|&b| b != 0).unwrap_or(7);
    enc_tlv(2, &bytes[first_nz..])
}

fn enc_sym(sid: u64) -> Vec<u8> {
    let bytes = sid.to_be_bytes();
    let first_nz = bytes.iter().position(|&b| b != 0).unwrap_or(7);
    enc_tlv(7, &bytes[first_nz..])
}

fn enc_str(s: &str) -> Vec<u8> {
    enc_tlv(8, s.as_bytes())
}

fn enc_list(items: Vec<Vec<u8>>) -> Vec<u8> {
    let flat: Vec<u8> = items.into_iter().flatten().collect();
    enc_tlv(11, &flat)
}

fn enc_struct(fields: Vec<(u64, Vec<u8>)>) -> Vec<u8> {
    let mut body = Vec::new();
    for (fid, val) in fields {
        body.extend_from_slice(&enc_varuint(fid));
        body.extend_from_slice(&val);
    }
    enc_tlv(13, &body)
}

fn enc_annot(annot_sids: &[u64], val: Vec<u8>) -> Vec<u8> {
    let mut ab = Vec::new();
    for &s in annot_sids {
        ab.extend_from_slice(&enc_varuint(s));
    }
    let mut inner = enc_varuint(ab.len() as u64);
    inner.extend_from_slice(&ab);
    inner.extend_from_slice(&val);
    enc_tlv(14, &inner)
}

fn make_sample_kfx_bytes() -> Vec<u8> {
    let mut meta_frag = ION_BVM.to_vec();
    meta_frag.extend_from_slice(&enc_annot(
        &[490],
        enc_struct(vec![(
            491,
            enc_list(vec![enc_struct(vec![(
                258,
                enc_list(vec![
                    enc_struct(vec![(492, enc_str("title")), (307, enc_str("KFX Test Novel"))]),
                    enc_struct(vec![(492, enc_str("author")), (307, enc_str("Jane Doe"))]),
                    enc_struct(vec![(492, enc_str("series_name")), (307, enc_str("KFX Saga"))]),
                ]),
            )])]),
        )]),
    ));

    let ch1_text = "Commander Lin stared out across the rings of Saturn from the observatory deck. The courier vessel Sparrow had arrived three hours ahead of schedule with an urgent cipher. ".repeat(3);

    let mut content_frag = ION_BVM.to_vec();
    content_frag.extend_from_slice(&enc_annot(
        &[145],
        enc_struct(vec![
            (180, enc_str("cnt_1")),
            (146, enc_list(vec![enc_str("Chapter 1: Saturn Rings"), enc_str(&ch1_text)])),
        ]),
    ));

    let mut story_frag = ION_BVM.to_vec();
    story_frag.extend_from_slice(&enc_annot(
        &[259],
        enc_struct(vec![
            (176, enc_str("story_1")),
            (
                146,
                enc_list(vec![
                    enc_struct(vec![(145, enc_struct(vec![(180, enc_str("cnt_1")), (403, enc_int(0))]))]),
                    enc_struct(vec![(145, enc_str(&ch1_text))]),
                ]),
            ),
        ]),
    ));

    let mut section_frag = ION_BVM.to_vec();
    section_frag.extend_from_slice(&enc_annot(
        &[260],
        enc_struct(vec![
            (174, enc_str("sec_1")),
            (141, enc_list(vec![enc_struct(vec![(176, enc_str("story_1"))])])),
        ]),
    ));

    let mut doc_frag = ION_BVM.to_vec();
    doc_frag.extend_from_slice(&enc_annot(
        &[538],
        enc_struct(vec![(
            169,
            enc_list(vec![enc_struct(vec![(170, enc_list(vec![enc_str("sec_1")]))])]),
        )]),
    ));

    let mut nav_frag = ION_BVM.to_vec();
    nav_frag.extend_from_slice(&enc_annot(
        &[389],
        enc_struct(vec![(
            392,
            enc_list(vec![enc_struct(vec![
                (235, enc_sym(212)),
                (
                    247,
                    enc_list(vec![enc_struct(vec![
                        (241, enc_struct(vec![(244, enc_str("Chapter 1: Saturn Rings"))])),
                        (246, enc_struct(vec![(155, enc_str("sec_1"))])),
                    ])]),
                ),
            ])]),
        )]),
    ));

    let frags: Vec<(u32, u32, Vec<u8>)> = vec![
        (490, 490, meta_frag),
        (145, 145, content_frag),
        (259, 259, story_frag),
        (260, 260, section_frag),
        (538, 538, doc_frag),
        (389, 389, nav_frag),
    ];

    let mut idx_table = Vec::new();
    let mut entity_stream = Vec::new();
    for (eid, etype, payload) in frags {
        let mut enty = Vec::new();
        enty.extend_from_slice(b"ENTY");
        enty.extend_from_slice(&1u16.to_le_bytes());
        enty.extend_from_slice(&10u32.to_le_bytes());
        enty.extend_from_slice(&payload);

        let off = entity_stream.len() as u64;
        let len = enty.len() as u64;
        entity_stream.extend_from_slice(&enty);

        idx_table.extend_from_slice(&eid.to_le_bytes());
        idx_table.extend_from_slice(&etype.to_le_bytes());
        idx_table.extend_from_slice(&off.to_le_bytes());
        idx_table.extend_from_slice(&len.to_le_bytes());
    }

    let info_offset: u32 = 18;
    let build_info = |idx_off: u64| -> Vec<u8> {
        let mut b = ION_BVM.to_vec();
        b.extend_from_slice(&enc_struct(vec![
            (411, enc_int(0)),
            (413, enc_int(idx_off)),
            (414, enc_int(idx_table.len() as u64)),
        ]));
        b
    };

    let probe = build_info(9999);
    let idx_offset = u64::from(info_offset) + probe.len() as u64;
    let info_bytes = build_info(idx_offset);
    let idx_offset = u64::from(info_offset) + info_bytes.len() as u64;
    let info_bytes = build_info(idx_offset);
    let header_len = (idx_offset as u32) + (idx_table.len() as u32);

    let mut out = Vec::new();
    out.extend_from_slice(b"CONT");
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&header_len.to_le_bytes());
    out.extend_from_slice(&info_offset.to_le_bytes());
    out.extend_from_slice(&(info_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(&info_bytes);
    out.extend_from_slice(&idx_table);
    out.extend_from_slice(&entity_stream);
    out
}

fn make_sample_epub(path: &Path) {
    let file = std::fs::File::create(path).unwrap();
    let mut zw = ZipWriter::new(file);
    let stored = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let deflated = SimpleFileOptions::default();

    zw.start_file("mimetype", stored).unwrap();
    zw.write_all(b"application/epub+zip").unwrap();

    zw.start_file("META-INF/container.xml", deflated).unwrap();
    zw.write_all(
        br#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#,
    )
    .unwrap();

    zw.start_file("OEBPS/content.opf", deflated).unwrap();
    zw.write_all(
        br#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="2.0" unique-identifier="BookId">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:identifier id="BookId">id-test-001</dc:identifier>
    <dc:title>Starlight Drift</dc:title>
    <dc:creator>Ada Lovelace</dc:creator>
    <dc:language>en</dc:language>
    <meta name="calibre:series" content="Orbital Chronicles"/>
    <meta name="calibre:series_index" content="1"/>
    <meta name="cover" content="cover-img"/>
  </metadata>
  <manifest>
    <item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>
    <item id="cover-img" href="cover.png" media-type="image/png"/>
    <item id="copy" href="copyright.xhtml" media-type="application/xhtml+xml"/>
    <item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
    <item id="ch2" href="ch2.xhtml" media-type="application/xhtml+xml"/>
    <item id="about" href="about.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine toc="ncx">
    <itemref idref="copy"/>
    <itemref idref="ch1"/>
    <itemref idref="ch2"/>
    <itemref idref="about"/>
  </spine>
</package>"#,
    )
    .unwrap();

    zw.start_file("OEBPS/toc.ncx", deflated).unwrap();
    zw.write_all(
        br#"<?xml version="1.0" encoding="utf-8"?>
<ncx xmlns="http://www.daisy.org/z3986/2005/ncx/" version="2005-1">
  <head><meta name="dtb:uid" content="id-test-001"/></head>
  <docTitle><text>Starlight Drift</text></docTitle>
  <navMap>
    <navPoint id="np1" playOrder="1">
      <navLabel><text>Copyright</text></navLabel>
      <content src="copyright.xhtml"/>
    </navPoint>
    <navPoint id="np2" playOrder="2">
      <navLabel><text>Part I: Departure</text></navLabel>
      <content src="ch1.xhtml"/>
      <navPoint id="np3" playOrder="3">
        <navLabel><text>The Signal</text></navLabel>
        <content src="ch1.xhtml"/>
      </navPoint>
      <navPoint id="np4" playOrder="4">
        <navLabel><text>Europa Orbit</text></navLabel>
        <content src="ch2.xhtml"/>
      </navPoint>
    </navPoint>
    <navPoint id="np5" playOrder="5">
      <navLabel><text>About the Author</text></navLabel>
      <content src="about.xhtml"/>
    </navPoint>
  </navMap>
</ncx>"#,
    )
    .unwrap();

    let png_bytes: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x02\x00\x00\x00\x90wS\xde\x00\x00\x00\x0cIDATx\x9cc\xf8\x0f\x00\x00\x01\x01\x00\x05\x18\xd8N\x00\x00\x00\x00IEND\xaeB`\x82";
    zw.start_file("OEBPS/cover.png", deflated).unwrap();
    zw.write_all(png_bytes).unwrap();

    zw.start_file("OEBPS/copyright.xhtml", deflated).unwrap();
    zw.write_all(
        b"<html><body><h1>Copyright</h1><p>Copyright \xc2\xa9 2026 Stellar Press. All rights reserved. ISBN 978-0-00-000000-0.</p></body></html>",
    )
    .unwrap();

    let ch1_para = "<p>Captain Elena Vance stood on the bridge of the starship Meridian listening to a strange pulse from Europa Station. A hooded stranger boarded at the last airlock before departure and vanished into the lower decks.</p>".repeat(4);
    zw.start_file("OEBPS/ch1.xhtml", deflated).unwrap();
    zw.write_all(format!("<html><body><h1>Chapter 1: The Signal</h1>{ch1_para}</body></html>").as_bytes())
        .unwrap();

    let ch2_para = "<p>The Meridian reached Europa Station under heavy patrol by the Helion Syndicate. Elena discovered the stranger was carrying an encrypted core from the vanished colony on Ganymede.</p>".repeat(4);
    zw.start_file("OEBPS/ch2.xhtml", deflated).unwrap();
    zw.write_all(format!("<html><body><h1>Chapter 2: Europa Orbit</h1>{ch2_para}</body></html>").as_bytes())
        .unwrap();

    let about_para = "<p>Ada Lovelace writes science fiction from Melbourne and loves tea and orbital mechanics.</p>".repeat(3);
    zw.start_file("OEBPS/about.xhtml", deflated).unwrap();
    zw.write_all(format!("<html><body><h1>About the Author</h1>{about_para}</body></html>").as_bytes())
        .unwrap();

    zw.finish().unwrap();
}

#[test]
fn test_parse_epub_metadata_hierarchy_and_filters() {
    let tmp = TempDir::new().unwrap();
    let epub_path = tmp.path().join("starlight.epub");
    make_sample_epub(&epub_path);

    let parsed = parse_ebook(&epub_path, None).unwrap();
    assert_eq!(parsed.source_format, "epub");
    assert_eq!(parsed.title, "Starlight Drift");
    assert_eq!(parsed.author, "Ada Lovelace");
    assert_eq!(parsed.series_name.as_deref(), Some("Orbital Chronicles"));
    assert_eq!(parsed.series_order, Some(1.0));
    assert!(parsed.cover_bytes.is_some());

    let story: Vec<_> = parsed.chapters.iter().filter(|c| !c.is_skipped).collect();
    let skipped: Vec<_> = parsed.chapters.iter().filter(|c| c.is_skipped).collect();
    assert_eq!(story.len(), 2);
    assert_eq!(skipped.len(), 2);
    assert_eq!(story[0].title, "The Signal");
    assert_eq!(story[0].part_title.as_deref(), Some("Part I: Departure"));
    assert_eq!(story[0].story_index, Some(1));
    assert_eq!(story[1].story_index, Some(2));
}

#[test]
fn test_parse_kfx_and_kfx_zip_pure_rust() {
    let tmp = TempDir::new().unwrap();
    let kfx_bytes = make_sample_kfx_bytes();

    // Direct .kfx
    let kfx_path = tmp.path().join("novel.kfx");
    std::fs::write(&kfx_path, &kfx_bytes).unwrap();
    let parsed = parse_ebook(&kfx_path, None).unwrap();
    assert_eq!(parsed.source_format, "kfx");
    assert_eq!(parsed.title, "KFX Test Novel");
    assert_eq!(parsed.author, "Jane Doe");
    assert_eq!(parsed.series_name.as_deref(), Some("KFX Saga"));
    let story: Vec<_> = parsed.chapters.iter().filter(|c| !c.is_skipped).collect();
    assert_eq!(story.len(), 1);
    assert_eq!(story[0].title, "Chapter 1: Saturn Rings");
    assert!(story[0].text.contains("Commander Lin"));
    assert_eq!(story[0].source_ref.as_deref(), Some("kfx:section:sec_1"));

    // Packaged .kfx-zip
    let zip_path = tmp.path().join("novel.kfx-zip");
    {
        let file = std::fs::File::create(&zip_path).unwrap();
        let mut zw = ZipWriter::new(file);
        zw.start_file("book.kfx", SimpleFileOptions::default()).unwrap();
        zw.write_all(&kfx_bytes).unwrap();
        zw.finish().unwrap();
    }
    let parsed_zip = parse_ebook(&zip_path, None).unwrap();
    assert_eq!(parsed_zip.title, "KFX Test Novel");
    assert_eq!(parsed_zip.chapters.iter().filter(|c| !c.is_skipped).count(), 1);
}

#[test]
fn test_kfx_drm_detection() {
    let tmp = TempDir::new().unwrap();
    let drm_path = tmp.path().join("locked.kfx");
    std::fs::write(&drm_path, b"DRMION\x00\x01fake-encrypted-payload").unwrap();
    let err = parse_ebook(&drm_path, None).unwrap_err();
    assert!(matches!(err, ParseError::KfxDrm(_)));
}
