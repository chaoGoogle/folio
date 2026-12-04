use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Cursor, Read, Write};
use std::path::Path;

use quick_xml::events::{BytesStart, BytesText, Event};
use quick_xml::{Reader, Writer};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::error::{DocxError, Result};

/// In-memory representation of a `.docx` ZIP archive preserving entry order and exact bytes.
#[derive(Debug, Clone)]
pub struct DocxArchive {
    entries: Vec<(String, Vec<u8>)>,
}

impl DocxArchive {
    /// Creates an empty archive.
    /// 构造并初始化 `xml_utils` 模块实例。
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    /// Reads a `.docx` file from disk and validates that `word/document.xml` exists.
    /// 读取 `from path`（所属模块：`xml_utils`）。
    pub fn read_from_path(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Err(DocxError::FileNotFound(path.to_path_buf()));
        }
        let bytes = fs::read(path)?;
        Self::read_from_bytes(&bytes)
    }

    /// Reads a `.docx` archive from an in-memory byte slice.
    /// 读取 `from bytes`（所属模块：`xml_utils`）。
    pub fn read_from_bytes(bytes: &[u8]) -> Result<Self> {
        let cursor = Cursor::new(bytes);
        let mut archive = ZipArchive::new(cursor)?;
        let mut entries = Vec::with_capacity(archive.len());
        let mut has_document = false;

        for i in 0..archive.len() {
            let mut file = archive.by_index(i)?;
            if file.is_dir() {
                continue;
            }
            let name = file.name()?.into_owned();
            if name == "word/document.xml" {
                has_document = true;
            }
            let mut buf = Vec::with_capacity(file.size() as usize);
            file.read_to_end(&mut buf)?;
            entries.push((name, buf));
        }

        if !has_document {
            return Err(DocxError::InvalidDocx(
                "missing required entry 'word/document.xml'".to_string(),
            ));
        }

        Ok(Self { entries })
    }

    /// Writes the archive to disk as a valid `.docx` ZIP file.
    /// 写入 `to path`（所属模块：`xml_utils`）。
    pub fn write_to_path(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let file = File::create(path)?;
        self.write_to_writer(file)
    }

    /// Writes the archive to an in-memory `Vec<u8>`.
    /// 写入 `to bytes`（所属模块：`xml_utils`）。
    pub fn write_to_bytes(&self) -> Result<Vec<u8>> {
        let mut cursor = Cursor::new(Vec::new());
        self.write_to_writer(&mut cursor)?;
        Ok(cursor.into_inner())
    }

    /// 写入 `to writer`（所属模块：`xml_utils`）。
    fn write_to_writer<W: Write + std::io::Seek>(&self, writer: W) -> Result<()> {
        let mut zip = ZipWriter::new(writer);
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for (name, data) in &self.entries {
            zip.start_file(name, options)?;
            zip.write_all(data)?;
        }
        zip.finish()?;
        Ok(())
    }

    /// 执行 `get` 内部处理逻辑（所属模块：`xml_utils`）。
    pub fn get(&self, name: &str) -> Option<&[u8]> {
        self.entries
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_slice())
    }

    /// 执行 `set` 内部处理逻辑（所属模块：`xml_utils`）。
    pub fn set(&mut self, name: impl Into<String>, data: Vec<u8>) {
        let name = name.into();
        if let Some((_, existing)) = self.entries.iter_mut().find(|(k, _)| k == &name) {
            *existing = data;
        } else {
            self.entries.push((name, data));
        }
    }

    /// 执行 `remove` 内部处理逻辑（所属模块：`xml_utils`）。
    pub fn remove(&mut self, name: &str) -> bool {
        let before = self.entries.len();
        self.entries.retain(|(k, _)| k != name);
        self.entries.len() < before
    }

    /// 执行 `retain` 内部处理逻辑（所属模块：`xml_utils`）。
    pub fn retain<F: FnMut(&str) -> bool>(&mut self, mut f: F) {
        self.entries.retain(|(k, _)| f(k.as_str()));
    }

    /// 执行 `entry names` 内部处理逻辑（所属模块：`xml_utils`）。
    pub fn entry_names(&self) -> Vec<String> {
        self.entries.iter().map(|(k, _)| k.clone()).collect()
    }

    /// 执行 `entries` 内部处理逻辑（所属模块：`xml_utils`）。
    pub fn entries(&self) -> &[(String, Vec<u8>)] {
        &self.entries
    }
}

impl Default for DocxArchive {
    /// 返回 `xml_utils` 结构的默认配置实例。
    fn default() -> Self {
        Self::new()
    }
}

/// Escapes plain text for safe inclusion inside XML element bodies or attribute values.
/// 执行 `xml escape` 内部处理逻辑（所属模块：`xml_utils`）。
pub fn xml_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        // Strip illegal XML 1.0 control characters so Microsoft Word never rejects repaired/generated XML
        if !matches!(ch, '\t' | '\n' | '\r' | '\u{20}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..='\u{10FFFF}') {
            continue;
        }
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Returns the local XML tag name without namespace prefix (e.g. `b"w:p"` -> `b"p"`).
/// 执行 `local name` 内部处理逻辑（所属模块：`xml_utils`）。
pub fn local_name(name: &[u8]) -> &[u8] {
    match name.iter().rposition(|&b| b == b':') {
        Some(pos) => &name[pos + 1..],
        None => name,
    }
}

/// Extracts all paragraph texts from a WordprocessingML XML part (`word/document.xml`, header, etc.).
/// 解码 `quick-xml` 0.41 拆分出的 `Event::GeneralRef`（如 `&amp;`、`&lt;`、`&#160;`、`&#x2014;`），防止替换或提取时丢字/重复。
pub(crate) fn decode_general_ref(raw_bytes: &[u8]) -> String {
    let raw = std::str::from_utf8(raw_bytes).unwrap_or("");
    match raw {
        "amp" => "&".to_string(),
        "lt" => "<".to_string(),
        "gt" => ">".to_string(),
        "quot" => "\"".to_string(),
        "apos" => "'".to_string(),
        _ => {
            if let Some(hex) = raw.strip_prefix("#x").or_else(|| raw.strip_prefix("#X")) {
                if let Some(ch) = u32::from_str_radix(hex, 16).ok().and_then(char::from_u32) {
                    return ch.to_string();
                }
            } else if let Some(dec) = raw.strip_prefix('#') {
                if let Some(ch) = dec.parse::<u32>().ok().and_then(char::from_u32) {
                    return ch.to_string();
                }
            }
            format!("&{raw};")
        }
    }
}

/// 剥离 XML 1.0 非法控制字符（保留 `\t`, `\n`, `\r`），防止写出损坏的 OOXML。
fn strip_illegal_xml_chars(input: &str) -> String {
    input
        .chars()
        .filter(|&c| {
            let cp = c as u32;
            cp == 0x09 || cp == 0x0A || cp == 0x0D || (cp >= 0x20 && cp != 0xFFFE && cp != 0xFFFF)
        })
        .collect()
}

/// 提取 `paragraphs from xml`（所属模块：`xml_utils`）。
pub fn extract_paragraphs_from_xml(xml: &[u8]) -> Result<Vec<String>> {
    let mut reader = Reader::from_reader(xml);
    reader.config_mut().trim_text(false);

    let mut buf = Vec::new();
    let mut paragraphs = Vec::new();
    let mut current_p: Option<String> = None;
    let mut in_t = false;

    loop {
        match reader.read_event_into(&mut buf)? {
            Event::Start(ref e) => {
                let name = e.name();
                match local_name(name.as_ref()) {
                    b"p" => current_p = Some(String::new()),
                    b"t" if current_p.is_some() => in_t = true,
                    _ => {}
                }
            }
            Event::Empty(ref e) => {
                if let Some(ref mut p) = current_p {
                    let name = e.name();
                    match local_name(name.as_ref()) {
                        b"tab" => p.push('\t'),
                        b"br" | b"cr" => p.push('\n'),
                        _ => {}
                    }
                }
            }
            Event::Text(ref e) => {
                if in_t {
                    if let Some(ref mut p) = current_p {
                        p.push_str(&e.xml_content(quick_xml::XmlVersion::Implicit1_0)?);
                    }
                }
            }
            Event::GeneralRef(ref e) => {
                if in_t {
                    if let Some(ref mut p) = current_p {
                        p.push_str(&decode_general_ref(e.as_ref()));
                    }
                }
            }
            Event::End(ref e) => {
                let name = e.name();
                match local_name(name.as_ref()) {
                    b"t" => in_t = false,
                    b"p" => {
                        if let Some(p) = current_p.take() {
                            paragraphs.push(p);
                        }
                        in_t = false;
                    }
                    _ => {}
                }
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }

    Ok(paragraphs)
}

/// Extracts structured text blocks (paragraphs and pipe-delimited table rows) for diffing.
/// 提取 `structured lines from xml`（所属模块：`xml_utils`）。
pub fn extract_structured_lines_from_xml(xml: &[u8]) -> Result<Vec<String>> {
    let mut reader = Reader::from_reader(xml);
    reader.config_mut().trim_text(false);

    let mut buf = Vec::new();
    let mut lines = Vec::new();
    let mut in_tbl = false;
    let mut in_tr = false;
    let mut in_tc = false;
    let mut current_row: Vec<String> = Vec::new();
    let mut current_cell: Vec<String> = Vec::new();
    let mut current_p: Option<String> = None;
    let mut in_t = false;

    loop {
        match reader.read_event_into(&mut buf)? {
            Event::Start(ref e) => {
                let name = e.name();
                match local_name(name.as_ref()) {
                    b"tbl" => in_tbl = true,
                    b"tr" if in_tbl => {
                        in_tr = true;
                        current_row.clear();
                    }
                    b"tc" if in_tr => {
                        in_tc = true;
                        current_cell.clear();
                    }
                    b"p" => current_p = Some(String::new()),
                    b"t" if current_p.is_some() => in_t = true,
                    _ => {}
                }
            }
            Event::Empty(ref e) => {
                if let Some(ref mut p) = current_p {
                    let name = e.name();
                    match local_name(name.as_ref()) {
                        b"tab" => p.push('\t'),
                        b"br" | b"cr" => p.push('\n'),
                        _ => {}
                    }
                }
            }
            Event::Text(ref e) => {
                if in_t {
                    if let Some(ref mut p) = current_p {
                        p.push_str(&e.xml_content(quick_xml::XmlVersion::Implicit1_0)?);
                    }
                }
            }
            Event::GeneralRef(ref e) => {
                if in_t {
                    if let Some(ref mut p) = current_p {
                        p.push_str(&decode_general_ref(e.as_ref()));
                    }
                }
            }
            Event::End(ref e) => {
                let name = e.name();
                match local_name(name.as_ref()) {
                    b"t" => in_t = false,
                    b"p" => {
                        if let Some(p) = current_p.take() {
                            if in_tc {
                                current_cell.push(p);
                            } else {
                                lines.push(p);
                            }
                        }
                        in_t = false;
                    }
                    b"tc" if in_tc => {
                        in_tc = false;
                        current_row.push(current_cell.join(" "));
                        current_cell.clear();
                    }
                    b"tr" if in_tr => {
                        in_tr = false;
                        lines.push(format!("[Table] {}", current_row.join(" | ")));
                        current_row.clear();
                    }
                    b"tbl" => in_tbl = false,
                    _ => {}
                }
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }

    Ok(lines)
}

/// Slot tracking a `<w:t>` element inside a buffered `<w:p>` event stream.
struct WtSlot {
    start_idx: usize,
    content_indices: Vec<usize>,
    original_text: String,
    full_start: usize,
    full_end: usize,
}

/// Rewrites `<w:p>` paragraphs in a WordprocessingML XML buffer using a span-based replacer.
///
/// The replacer receives the concatenated text of all `<w:t>` runs in a paragraph and returns
/// non-overlapping byte spans `(start, end, replacement)` to apply. Unmatched paragraphs are
/// emitted verbatim with zero formatting loss. Matched spans spanning multiple `<w:t>` nodes
/// preserve the formatting (`<w:rPr>`) of the first affected run and all unaffected runs.
/// 执行 `rewrite paragraphs in xml` 内部处理逻辑（所属模块：`xml_utils`）。
pub fn rewrite_paragraphs_in_xml<F>(
    xml: &[u8],
    process_body: bool,
    process_tables: bool,
    mut find_replacements: F,
) -> Result<(Vec<u8>, usize)>
where
    F: FnMut(&str) -> Vec<(usize, usize, String)>,
{
    let mut reader = Reader::from_reader(xml);
    reader.config_mut().trim_text(false);

    let mut writer = Writer::new(Cursor::new(Vec::with_capacity(xml.len())));
    let mut buf = Vec::new();
    let mut tbl_depth: usize = 0;
    // Stack of (in_scope, buffered_events) to support nested <w:p> (e.g. text boxes)
    let mut p_stack: Vec<(bool, Vec<Event<'static>>)> = Vec::new();
    let mut total_replacements: usize = 0;

    loop {
        let ev = reader.read_event_into(&mut buf)?.into_owned();
        match &ev {
            Event::Eof => break,
            Event::Start(e) => {
                let qname = e.name();
                let lname = local_name(qname.as_ref());
                if lname == b"tbl" {
                    tbl_depth += 1;
                }
                if lname == b"p" {
                    let in_scope =
                        (tbl_depth == 0 && process_body) || (tbl_depth > 0 && process_tables);
                    p_stack.push((in_scope, vec![ev]));
                } else if let Some((_, frame)) = p_stack.last_mut() {
                    frame.push(ev);
                } else {
                    writer.write_event(ev)?;
                }
            }
            Event::End(e) => {
                let qname = e.name();
                let lname = local_name(qname.as_ref());
                if lname == b"tbl" {
                    tbl_depth = tbl_depth.saturating_sub(1);
                }
                if lname == b"p" {
                    if let Some((in_scope, mut frame)) = p_stack.pop() {
                        frame.push(ev);
                        let processed = if in_scope {
                            let (out_events, count) =
                                apply_replacements_to_paragraph(frame, &mut find_replacements)?;
                            total_replacements += count;
                            out_events
                        } else {
                            frame
                        };

                        if let Some((_, parent_frame)) = p_stack.last_mut() {
                            parent_frame.extend(processed);
                        } else {
                            for out_ev in processed {
                                writer.write_event(out_ev)?;
                            }
                        }
                    } else {
                        writer.write_event(ev)?;
                    }
                } else if let Some((_, frame)) = p_stack.last_mut() {
                    frame.push(ev);
                } else {
                    writer.write_event(ev)?;
                }
            }
            _ => {
                if let Some((_, frame)) = p_stack.last_mut() {
                    frame.push(ev);
                } else {
                    writer.write_event(ev)?;
                }
            }
        }
        buf.clear();
    }

    Ok((writer.into_inner().into_inner(), total_replacements))
}

/// 应用 `replacements to paragraph`（所属模块：`xml_utils`）。
fn apply_replacements_to_paragraph<F>(
    mut events: Vec<Event<'static>>,
    find_replacements: &mut F,
) -> Result<(Vec<Event<'static>>, usize)>
where
    F: FnMut(&str) -> Vec<(usize, usize, String)>,
{
    let mut slots: Vec<WtSlot> = Vec::new();
    let mut full_text = String::new();
    let mut nested_p_depth: usize = 0;
    let mut active_wt_start: Option<usize> = None;
    let mut active_content_indices: Vec<usize> = Vec::new();
    let mut active_text = String::new();

    for (idx, ev) in events.iter().enumerate() {
        match ev {
            Event::Start(e) => {
                let qname = e.name();
                let lname = local_name(qname.as_ref());
                if idx > 0 && lname == b"p" {
                    nested_p_depth += 1;
                } else if nested_p_depth == 0 && lname == b"t" {
                    active_wt_start = Some(idx);
                    active_content_indices.clear();
                    active_text.clear();
                }
            }
            Event::Text(e) if nested_p_depth == 0 && active_wt_start.is_some() => {
                let unescaped = e.xml_content(quick_xml::XmlVersion::Implicit1_0)?;
                active_text.push_str(&unescaped);
                active_content_indices.push(idx);
            }
            Event::GeneralRef(e) if nested_p_depth == 0 && active_wt_start.is_some() => {
                active_text.push_str(&decode_general_ref(e.as_ref()));
                active_content_indices.push(idx);
            }
            Event::End(e) => {
                let qname = e.name();
                let lname = local_name(qname.as_ref());
                if lname == b"p" && nested_p_depth > 0 {
                    nested_p_depth -= 1;
                } else if nested_p_depth == 0 && lname == b"t" {
                    if let Some(start_idx) = active_wt_start.take() {
                        let full_start = full_text.len();
                        full_text.push_str(&active_text);
                        let full_end = full_text.len();
                        slots.push(WtSlot {
                            start_idx,
                            content_indices: std::mem::take(&mut active_content_indices),
                            original_text: std::mem::take(&mut active_text),
                            full_start,
                            full_end,
                        });
                    }
                }
            }
            _ => {}
        }
    }

    if slots.is_empty() {
        return Ok((events, 0));
    }

    let spans = find_replacements(&full_text);
    if spans.is_empty() {
        return Ok((events, 0));
    }

    let match_count = spans.len();
    let mut slot_texts: Vec<String> = slots.iter().map(|s| s.original_text.clone()).collect();
    let mut modified_slots: HashSet<usize> = HashSet::new();

    // Apply spans from right to left so earlier local byte offsets remain valid.
    for (m_start, m_end, replacement) in spans.into_iter().rev() {
        let mut overlapping = Vec::new();
        for (i, slot) in slots.iter().enumerate() {
            if m_start == m_end {
                if m_start >= slot.full_start && m_start <= slot.full_end {
                    overlapping.push(i);
                    break;
                }
            } else if slot.full_end > m_start && slot.full_start < m_end {
                overlapping.push(i);
            }
        }

        if overlapping.is_empty() {
            continue;
        }

        let first = overlapping[0];
        let last = *overlapping.last().unwrap();

        if first == last {
            let local_start = m_start - slots[first].full_start;
            let local_end = m_end - slots[first].full_start;
            slot_texts[first].replace_range(local_start..local_end, &replacement);
            modified_slots.insert(first);
        } else {
            let local_end = m_end - slots[last].full_start;
            slot_texts[last].replace_range(..local_end, "");
            modified_slots.insert(last);

            for &mid in &overlapping[1..overlapping.len() - 1] {
                slot_texts[mid].clear();
                modified_slots.insert(mid);
            }

            let local_start = m_start - slots[first].full_start;
            slot_texts[first].replace_range(local_start.., &replacement);
            modified_slots.insert(first);
        }
    }

    // Apply updates back to the XML events (in reverse order of indices for safe insertions).
    let mut insertions: Vec<(usize, Event<'static>)> = Vec::new();
    for (i, slot) in slots.iter().enumerate() {
        if !modified_slots.contains(&i) {
            continue;
        }
        let new_text = strip_illegal_xml_chars(&slot_texts[i]);

        // Ensure xml:space="preserve" when leading/trailing whitespace exists.
        if new_text.starts_with(char::is_whitespace) || new_text.ends_with(char::is_whitespace) {
            if let Event::Start(ref mut start_tag) = events[slot.start_idx] {
                let has_space_attr = start_tag
                    .attributes()
                    .flatten()
                    .any(|a| a.key.as_ref() == b"xml:space");
                if !has_space_attr {
                    let mut owned = start_tag.to_owned();
                    owned.push_attribute(("xml:space", "preserve"));
                    *start_tag = owned;
                }
            }
        }

        if let Some((&first_idx, rest_indices)) = slot.content_indices.split_first() {
            events[first_idx] = Event::Text(BytesText::new(&new_text).into_owned());
            for &extra_idx in rest_indices {
                events[extra_idx] = Event::Text(BytesText::new("").into_owned());
            }
        } else if !new_text.is_empty() {
            insertions.push((
                slot.start_idx + 1,
                Event::Text(BytesText::new(&new_text).into_owned()),
            ));
        }
    }

    for (pos, ev) in insertions.into_iter().rev() {
        events.insert(pos, ev);
    }

    Ok((events, match_count))
}

/// Ensures `[Content_Types].xml` declares a `<Default Extension="..." ContentType="..."/>`.
/// 确保就绪 `content type default`（所属模块：`xml_utils`）。
pub fn ensure_content_type_default(
    content_types_xml: &[u8],
    extension: &str,
    content_type: &str,
) -> Result<Vec<u8>> {
    let mut reader = Reader::from_reader(content_types_xml);
    reader.config_mut().trim_text(false);
    let mut writer = Writer::new(Cursor::new(Vec::with_capacity(content_types_xml.len() + 64)));
    let mut buf = Vec::new();
    let mut already_exists = false;
    let ext_lower = extension.to_ascii_lowercase();

    // First pass check
    {
        let mut check_reader = Reader::from_reader(content_types_xml);
        let mut check_buf = Vec::new();
        loop {
            match check_reader.read_event_into(&mut check_buf)? {
                Event::Empty(ref e) | Event::Start(ref e)
                    if local_name(e.name().as_ref()) == b"Default" =>
                {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == b"Extension" {
                            if let Ok(val) = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
                                if val.eq_ignore_ascii_case(&ext_lower) {
                                    already_exists = true;
                                }
                            }
                        }
                    }
                }
                Event::Eof => break,
                _ => {}
            }
            check_buf.clear();
        }
    }

    if already_exists {
        return Ok(content_types_xml.to_vec());
    }

    let mut inserted = false;
    loop {
        let ev = reader.read_event_into(&mut buf)?.into_owned();
        match &ev {
            Event::Eof => break,
            Event::Start(e) if !inserted && local_name(e.name().as_ref()) == b"Types" => {
                writer.write_event(ev)?;
                let mut def = BytesStart::new("Default");
                def.push_attribute(("Extension", ext_lower.as_str()));
                def.push_attribute(("ContentType", content_type));
                writer.write_event(Event::Empty(def))?;
                inserted = true;
            }
            _ => writer.write_event(ev)?,
        }
        buf.clear();
    }

    Ok(writer.into_inner().into_inner())
}

/// Removes `<Override PartName="..."/>` elements matching `should_remove` from `[Content_Types].xml`.
/// 移除 `content type overrides`（所属模块：`xml_utils`）。
pub fn remove_content_type_overrides<F>(
    content_types_xml: &[u8],
    mut should_remove: F,
) -> Result<Vec<u8>>
where
    F: FnMut(&str) -> bool,
{
    let mut reader = Reader::from_reader(content_types_xml);
    reader.config_mut().trim_text(false);
    let mut writer = Writer::new(Cursor::new(Vec::with_capacity(content_types_xml.len())));
    let mut buf = Vec::new();
    let mut skip_depth: usize = 0;

    loop {
        let ev = reader.read_event_into(&mut buf)?.into_owned();
        match &ev {
            Event::Eof => break,
            Event::Empty(e) if skip_depth == 0 && local_name(e.name().as_ref()) == b"Override" => {
                let mut part_name = String::new();
                for attr in e.attributes().flatten() {
                    if attr.key.as_ref() == b"PartName" {
                        if let Ok(v) = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
                            part_name = v.into_owned();
                        }
                    }
                }
                if !should_remove(&part_name) {
                    writer.write_event(ev)?;
                }
            }
            Event::Start(e) if skip_depth == 0 && local_name(e.name().as_ref()) == b"Override" => {
                let mut part_name = String::new();
                for attr in e.attributes().flatten() {
                    if attr.key.as_ref() == b"PartName" {
                        if let Ok(v) = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
                            part_name = v.into_owned();
                        }
                    }
                }
                if should_remove(&part_name) {
                    skip_depth = 1;
                } else {
                    writer.write_event(ev)?;
                }
            }
            Event::Start(_) if skip_depth > 0 => skip_depth += 1,
            Event::End(_) if skip_depth > 0 => skip_depth -= 1,
            _ if skip_depth == 0 => writer.write_event(ev)?,
            _ => {}
        }
        buf.clear();
    }

    Ok(writer.into_inner().into_inner())
}

/// Removes `<Relationship>` elements matching `should_remove(rel_type, target)` from a `.rels` XML.
/// 移除 `relationships`（所属模块：`xml_utils`）。
pub fn remove_relationships<F>(
    rels_xml: &[u8],
    mut should_remove: F,
) -> Result<(Vec<u8>, Vec<String>)>
where
    F: FnMut(&str, &str) -> bool,
{
    let mut reader = Reader::from_reader(rels_xml);
    reader.config_mut().trim_text(false);
    let mut writer = Writer::new(Cursor::new(Vec::with_capacity(rels_xml.len())));
    let mut buf = Vec::new();
    let mut removed_ids = Vec::new();
    let mut skip_depth: usize = 0;

    loop {
        let ev = reader.read_event_into(&mut buf)?.into_owned();
        match &ev {
            Event::Eof => break,
            Event::Empty(e)
                if skip_depth == 0 && local_name(e.name().as_ref()) == b"Relationship" =>
            {
                let (id, rel_type, target) = parse_rel_attrs(e);
                if should_remove(&rel_type, &target) {
                    if !id.is_empty() {
                        removed_ids.push(id);
                    }
                } else {
                    writer.write_event(ev)?;
                }
            }
            Event::Start(e)
                if skip_depth == 0 && local_name(e.name().as_ref()) == b"Relationship" =>
            {
                let (id, rel_type, target) = parse_rel_attrs(e);
                if should_remove(&rel_type, &target) {
                    if !id.is_empty() {
                        removed_ids.push(id);
                    }
                    skip_depth = 1;
                } else {
                    writer.write_event(ev)?;
                }
            }
            Event::Start(_) if skip_depth > 0 => skip_depth += 1,
            Event::End(_) if skip_depth > 0 => skip_depth -= 1,
            _ if skip_depth == 0 => writer.write_event(ev)?,
            _ => {}
        }
        buf.clear();
    }

    Ok((writer.into_inner().into_inner(), removed_ids))
}

/// 解析 `rel attrs`（所属模块：`xml_utils`）。
fn parse_rel_attrs(e: &BytesStart<'_>) -> (String, String, String) {
    let mut id = String::new();
    let mut rel_type = String::new();
    let mut target = String::new();
    for attr in e.attributes().flatten() {
        match attr.key.as_ref() {
            b"Id" => {
                if let Ok(v) = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
                    id = v.into_owned();
                }
            }
            b"Type" => {
                if let Ok(v) = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
                    rel_type = v.into_owned();
                }
            }
            b"Target" => {
                if let Ok(v) = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
                    target = v.into_owned();
                }
            }
            _ => {}
        }
    }
    (id, rel_type, target)
}

/// Strips XML elements whose local name is in `tag_local_names` (including their entire subtree).
/// 去除 `xml elements`（所属模块：`xml_utils`）。
pub fn strip_xml_elements(xml: &[u8], tag_local_names: &[&[u8]]) -> Result<(Vec<u8>, usize)> {
    let mut reader = Reader::from_reader(xml);
    reader.config_mut().trim_text(false);
    let mut writer = Writer::new(Cursor::new(Vec::with_capacity(xml.len())));
    let mut buf = Vec::new();
    let mut skip_depth: usize = 0;
    let mut removed_count: usize = 0;

    loop {
        let ev = reader.read_event_into(&mut buf)?.into_owned();
        match &ev {
            Event::Eof => break,
            Event::Empty(e) if skip_depth == 0 => {
                let qname = e.name();
                let lname = local_name(qname.as_ref());
                if tag_local_names.contains(&lname) {
                    removed_count += 1;
                } else {
                    writer.write_event(ev)?;
                }
            }
            Event::Start(e) if skip_depth == 0 => {
                let qname = e.name();
                let lname = local_name(qname.as_ref());
                if tag_local_names.contains(&lname) {
                    removed_count += 1;
                    skip_depth = 1;
                } else {
                    writer.write_event(ev)?;
                }
            }
            Event::Start(_) if skip_depth > 0 => skip_depth += 1,
            Event::End(_) if skip_depth > 0 => skip_depth -= 1,
            _ if skip_depth == 0 => writer.write_event(ev)?,
            _ => {}
        }
        buf.clear();
    }

    Ok((writer.into_inner().into_inner(), removed_count))
}
