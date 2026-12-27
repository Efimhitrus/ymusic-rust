//! Встраивание Win32-ресурсов в exe: иконка приложения и сведения о версии.
//!
//! Без ресурсов `RT_GROUP_ICON`/`RT_ICON` в самом exe Проводник, Диспетчер задач и
//! закреплённые ярлыки показывают стандартную заглушку: иконка окна, заданная через
//! `ViewportBuilder::with_icon`, хранится только в памяти процесса и на файл не влияет.
//!
//! `windres`/`rc.exe` в окружении нет, а C-компилятора для сборки сторонних crate нет,
//! поэтому COFF-объект с ресурсами собирается здесь вручную (формат повторяет вывод
//! `llvm-cvtres`): секция `.rsrc$01` с деревом ресурсов и релокациями, `.rsrc$02` с данными.
//! Объект передаётся линкеру через `cargo:rustc-link-arg-bins`.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::PathBuf;

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const RT_VERSION: u16 = 16;
const LANG_NEUTRAL: u16 = 0;
const LANG_EN_US: u16 = 0x0409;

/// Один ресурс Win32: тип, имя (ordinal) и язык.
struct Resource {
    kind: u16,
    name: u16,
    lang: u16,
    data: Vec<u8>,
}

fn main() {
    println!("cargo:rerun-if-changed=assets/app.ico");
    println!("cargo:rerun-if-changed=build.rs");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let (machine, reloc_type) = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("x86_64") => (0x8664_u16, 0x0003_u16),
        Ok("x86") => (0x014C, 0x0007),
        Ok("aarch64") => (0xAA64, 0x0002),
        Ok("arm64ec") => (0xA641, 0x0002),
        other => panic!("ресурсы Win32: неподдерживаемая архитектура {other:?}"),
    };

    let resources = build_resources().unwrap_or_else(|e| panic!("ресурсы Win32: {e}"));
    let object = emit_coff(machine, reloc_type, &resources);
    let path = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR")).join("ymusic_resources.obj");
    fs::write(&path, object).expect("запись ymusic_resources.obj");
    println!("cargo:rustc-link-arg-bins={}", path.display());
}

fn build_resources() -> Result<Vec<Resource>, Box<dyn std::error::Error>> {
    let ico = fs::read("assets/app.ico")?;
    let images = parse_ico(&ico)?;

    let mut resources = Vec::with_capacity(images.len() + 2);
    for (index, image) in images.iter().enumerate() {
        resources.push(Resource {
            kind: RT_ICON,
            name: u16::try_from(index + 1)?,
            lang: LANG_NEUTRAL,
            data: image.png.clone(),
        });
    }

    // GRPICONDIR + GRPICONDIRENTRY: имя группы 1 — её берут Проводник/Диспетчер задач.
    let mut group = Vec::with_capacity(6 + 14 * images.len());
    put_u16(&mut group, 0); // reserved
    put_u16(&mut group, 1); // type = icon
    put_u16(&mut group, u16::try_from(images.len())?);
    for (index, image) in images.iter().enumerate() {
        group.push(if image.size >= 256 { 0 } else { image.size as u8 });
        group.push(if image.size >= 256 { 0 } else { image.size as u8 });
        group.push(0); // color count
        group.push(0); // reserved
        put_u16(&mut group, 1); // planes
        put_u16(&mut group, 32); // bit count
        put_u32(&mut group, u32::try_from(image.png.len())?);
        put_u16(&mut group, u16::try_from(index + 1)?);
    }
    resources.push(Resource {
        kind: RT_GROUP_ICON,
        name: 1,
        lang: LANG_NEUTRAL,
        data: group,
    });

    resources.push(Resource {
        kind: RT_VERSION,
        name: 1,
        lang: LANG_EN_US,
        data: version_info(),
    });

    resources.sort_by_key(|r| (r.kind, r.name, r.lang));
    Ok(resources)
}

struct IcoImage {
    size: u16,
    png: Vec<u8>,
}

/// Читает PNG-изображения из `.ico` (без DIB): Windows 10/11 загружает такие иконки.
fn parse_ico(data: &[u8]) -> Result<Vec<IcoImage>, Box<dyn std::error::Error>> {
    if data.len() < 6 || read_u16(data, 0)? != 0 || read_u16(data, 2)? != 1 {
        return Err("assets/app.ico: не файл иконки".into());
    }
    let count = usize::from(read_u16(data, 4)?);
    let mut images = Vec::with_capacity(count);
    for index in 0..count {
        let entry = 6 + index * 16;
        let width = data.get(entry).copied().ok_or("assets/app.ico: обрезан")?;
        let height = data.get(entry + 1).copied().ok_or("assets/app.ico: обрезан")?;
        let size = if width == 0 { 256 } else { u16::from(width) };
        if height != width {
            return Err("assets/app.ico: изображения должны быть квадратными".into());
        }
        let bytes = usize::try_from(read_u32(data, entry + 8)?)?;
        let offset = usize::try_from(read_u32(data, entry + 12)?)?;
        let png = data
            .get(offset..offset.checked_add(bytes).ok_or("assets/app.ico: обрезан")?)
            .ok_or("assets/app.ico: обрезан")?;
        if !png.starts_with(b"\x89PNG\r\n\x1a\n") {
            return Err("assets/app.ico: поддерживаются только PNG-изображения".into());
        }
        images.push(IcoImage {
            size,
            png: png.to_vec(),
        });
    }
    if !images.iter().any(|i| i.size == 256) {
        return Err("assets/app.ico: нужен размер 256 px".into());
    }
    Ok(images)
}

/// VS_VERSIONINFO с FileDescription/ProductName (имя процесса в Диспетчере задач).
fn version_info() -> Vec<u8> {
    let version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.1.0".into());
    let mut parts = version.split('.').map(|p| p.parse::<u16>().unwrap_or(0));
    let (major, minor, patch) = (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    );
    let version_text = format!("{major}.{minor}.{patch}.0");

    let strings = [
        ("CompanyName", "ymusic"),
        ("FileDescription", "Яндекс Музыка"),
        ("FileVersion", version_text.as_str()),
        ("InternalName", "ymusic"),
        ("LegalCopyright", "MIT License"),
        ("OriginalFilename", "ymusic.exe"),
        ("ProductName", "Яндекс Музыка"),
        ("ProductVersion", version_text.as_str()),
    ];

    let mut out = Vec::new();
    node(&mut out, "VS_VERSION_INFO", 0, 52, |out| {
        put_u32(out, 0xFEEF_04BD); // dwSignature
        put_u32(out, 0x0001_0000); // dwStrucVersion
        put_u16(out, minor); // dwFileVersionMS
        put_u16(out, major);
        put_u16(out, 0); // dwFileVersionLS
        put_u16(out, patch);
        put_u16(out, minor); // dwProductVersionMS
        put_u16(out, major);
        put_u16(out, 0); // dwProductVersionLS
        put_u16(out, patch);
        put_u32(out, 0x3F); // dwFileFlagsMask
        put_u32(out, 0); // dwFileFlags
        put_u32(out, 0x0004_0004); // VOS_NT_WINDOWS32
        put_u32(out, 1); // VFT_APP
        put_u32(out, 0); // dwFileSubtype
        put_u32(out, 0); // dwFileDateMS
        put_u32(out, 0); // dwFileDateLS

        node(out, "StringFileInfo", 1, 0, |out| {
            node(out, "040904B0", 1, 0, |out| {
                for (key, value) in strings {
                    let units = u16::try_from(value.encode_utf16().count() + 1).expect("строка версии");
                    node(out, key, 1, units, |out| put_utf16z(out, value));
                }
            });
        });
        node(out, "VarFileInfo", 1, 0, |out| {
            node(out, "Translation", 0, 4, |out| {
                put_u16(out, LANG_EN_US);
                put_u16(out, 1200); // UTF-16
            });
        });
    });
    out
}

/// Блок VS_VERSIONINFO: заголовок, ключ UTF-16, выравнивание до 4, тело.
fn node(out: &mut Vec<u8>, key: &str, kind: u16, value_length: u16, body: impl FnOnce(&mut Vec<u8>)) {
    pad(out, 4);
    let start = out.len();
    put_u16(out, 0); // wLength, заполняется ниже
    put_u16(out, value_length);
    put_u16(out, kind);
    put_utf16z(out, key);
    pad(out, 4);
    body(out);
    let length = u16::try_from(out.len() - start).expect("длина блока версии");
    out[start..start + 2].copy_from_slice(&length.to_le_bytes());
}

/// COFF-объект ресурсов: заголовок, `.rsrc$01` (дерево + релокации), `.rsrc$02` (данные), символы.
fn emit_coff(machine: u16, reloc_type: u16, resources: &[Resource]) -> Vec<u8> {
    let count = u32::try_from(resources.len()).expect("число ресурсов");
    assert!(count < 0xFFFF, "переполнение релокаций");

    let mut names: BTreeMap<u16, Vec<u16>> = BTreeMap::new();
    let mut languages: BTreeMap<(u16, u16), Vec<u16>> = BTreeMap::new();
    for resource in resources {
        names.entry(resource.kind).or_default().push(resource.name);
        languages
            .entry((resource.kind, resource.name))
            .or_default()
            .push(resource.lang);
    }
    for values in names.values_mut() {
        values.sort_unstable();
        values.dedup();
    }
    for values in languages.values_mut() {
        values.sort_unstable();
        values.dedup();
    }

    // Смещения таблиц: корень, таблицы типов, таблицы имён, записи данных.
    let mut next = 16 + 8 * u32::try_from(names.len()).expect("число типов");
    let mut type_offsets = BTreeMap::new();
    for &kind in names.keys() {
        type_offsets.insert(kind, next);
        next += 16 + 8 * u32::try_from(names[&kind].len()).expect("число имён");
    }
    let mut name_offsets = BTreeMap::new();
    for (&(kind, name), values) in &languages {
        name_offsets.insert((kind, name), next);
        next += 16 + 8 * u32::try_from(values.len()).expect("число языков");
    }
    let data_entries = next;
    let directory_size = data_entries + 16 * count;
    let relocations_start = 100 + directory_size;
    let data_start = align(relocations_start + 10 * count, 8);
    let mut data_size = 0_u32;
    for resource in resources {
        data_size += align(u32::try_from(resource.data.len()).expect("размер ресурса"), 8);
    }
    let symbols_start = data_start + data_size;
    let symbols_count = count + 5;

    let mut out = Vec::with_capacity(
        usize::try_from(symbols_start + 18 * symbols_count + 4).expect("размер объекта"),
    );

    // Заголовок COFF и две секции, как у llvm-cvtres.
    put_u16(&mut out, machine);
    put_u16(&mut out, 2); // NumberOfSections
    put_u32(&mut out, 0); // TimeDateStamp
    put_u32(&mut out, symbols_start);
    put_u32(&mut out, symbols_count);
    put_u16(&mut out, 0); // SizeOfOptionalHeader
    put_u16(&mut out, 0x0100); // IMAGE_FILE_32BIT_MACHINE
    section_header(&mut out, b".rsrc$01", directory_size, 100, relocations_start, count as u16);
    section_header(&mut out, b".rsrc$02", data_size, data_start, 0, 0);

    // Корневая таблица: типы ресурсов.
    table_header(&mut out, u16::try_from(names.len()).expect("типы"));
    for (&kind, _) in &names {
        put_u32(&mut out, u32::from(kind));
        put_u32(&mut out, 0x8000_0000 | type_offsets[&kind]);
    }

    // Таблицы имён внутри каждого типа.
    for (&kind, resource_names) in &names {
        table_header(&mut out, u16::try_from(resource_names.len()).expect("имена"));
        for &name in resource_names {
            put_u32(&mut out, u32::from(name));
            put_u32(&mut out, 0x8000_0000 | name_offsets[&(kind, name)]);
        }
    }

    // Таблицы языков и ссылки на записи данных.
    let mut entry_offsets = BTreeMap::new();
    let mut entry_index = 0_u32;
    for (&(kind, name), values) in &languages {
        table_header(&mut out, u16::try_from(values.len()).expect("языки"));
        for &lang in values {
            put_u32(&mut out, u32::from(lang));
            put_u32(&mut out, data_entries + 16 * entry_index);
            entry_offsets.insert((kind, name, lang), entry_index);
            entry_index += 1;
        }
    }

    // IMAGE_RESOURCE_DATA_ENTRY: OffsetToData проставит релокация.
    for resource in resources {
        put_u32(&mut out, 0);
        put_u32(&mut out, u32::try_from(resource.data.len()).expect("размер ресурса"));
        put_u32(&mut out, 0); // CodePage
        put_u32(&mut out, 0); // Reserved
    }

    // Релокации ADDR32NB на символы данных $R000000…
    for index in 0..count {
        put_u32(&mut out, data_entries + 16 * index);
        put_u32(&mut out, 5 + index);
        put_u16(&mut out, reloc_type);
    }
    pad(&mut out, 8);

    // Данные ресурсов с выравниванием 8.
    for resource in resources {
        out.extend_from_slice(&resource.data);
        pad(&mut out, 8);
    }

    // Таблица символов.
    symbol(&mut out, b"@feat.00", 0x11, 0xFFFF, 0);
    symbol(&mut out, b".rsrc$01", 0, 1, 1);
    section_aux(&mut out, directory_size, count as u16);
    symbol(&mut out, b".rsrc$02", 0, 2, 1);
    section_aux(&mut out, data_size, 0);
    let mut data_offset = 0_u32;
    for (index, resource) in resources.iter().enumerate() {
        symbol(&mut out, &data_symbol(index), data_offset, 2, 0);
        data_offset += align(u32::try_from(resource.data.len()).expect("размер ресурса"), 8);
    }
    put_u32(&mut out, 0); // пустая таблица строк

    // Проверка, что таблицы языков ссылаются на все ресурсы.
    assert_eq!(entry_offsets.len(), resources.len());
    out
}

fn section_header(
    out: &mut Vec<u8>,
    name: &[u8; 8],
    size: u32,
    data: u32,
    relocations: u32,
    relocation_count: u16,
) {
    out.extend_from_slice(name);
    put_u32(out, 0); // VirtualSize
    put_u32(out, 0); // VirtualAddress
    put_u32(out, size);
    put_u32(out, data);
    put_u32(out, relocations);
    put_u32(out, 0); // PointerToLinenumbers
    put_u16(out, relocation_count);
    put_u16(out, 0); // NumberOfLinenumbers
    put_u32(out, 0x4000_0040); // CNT_INITIALIZED_DATA | MEM_READ
}

fn table_header(out: &mut Vec<u8>, id_entries: u16) {
    put_u32(out, 0); // Characteristics
    put_u32(out, 0); // TimeDateStamp
    put_u32(out, 0); // MajorVersion/MinorVersion
    put_u16(out, 0); // NumberOfNamedEntries
    put_u16(out, id_entries);
}

fn symbol(out: &mut Vec<u8>, name: &[u8; 8], value: u32, section: u16, aux_count: u8) {
    out.extend_from_slice(name);
    put_u32(out, value);
    put_u16(out, section);
    put_u16(out, 0); // Type
    out.extend_from_slice(&[3, aux_count]); // IMAGE_SYM_CLASS_STATIC
}

fn section_aux(out: &mut Vec<u8>, size: u32, relocation_count: u16) {
    put_u32(out, size);
    put_u16(out, relocation_count);
    out.extend_from_slice(&[0; 12]);
}

fn data_symbol(index: usize) -> [u8; 8] {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    let mut name = *b"$R000000";
    for (digit, shift) in name[2..].iter_mut().zip([20_u32, 16, 12, 8, 4, 0]) {
        *digit = DIGITS[((index as u32 >> shift) & 0xF) as usize];
    }
    name
}

fn align(value: u32, alignment: u32) -> u32 {
    value
        .checked_next_multiple_of(alignment)
        .expect("выравнивание ресурсов")
}

fn pad(out: &mut Vec<u8>, alignment: usize) {
    while out.len() % alignment != 0 {
        out.push(0);
    }
}

fn put_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put_utf16z(out: &mut Vec<u8>, text: &str) {
    for unit in text.encode_utf16().chain([0]) {
        put_u16(out, unit);
    }
}

fn read_u16(data: &[u8], offset: usize) -> Result<u16, Box<dyn std::error::Error>> {
    let bytes = data.get(offset..offset + 2).ok_or("assets/app.ico: обрезан")?;
    Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn read_u32(data: &[u8], offset: usize) -> Result<u32, Box<dyn std::error::Error>> {
    let bytes = data.get(offset..offset + 4).ok_or("assets/app.ico: обрезан")?;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}
