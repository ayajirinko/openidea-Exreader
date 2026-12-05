use std::ops::Range;

use openidea_plugin::host::{self, fs, storage};
use openidea_plugin::views::{Button, View, ViewEvent, Viewport, Views};
use openidea_plugin::{
    Context, Error, Invocation, NotificationLevel, Plugin, StatusItem, StatusMenuEntry,
    register_plugin,
};

const ITEM: &str = "text";
const E_BUTTON: &str = "import-txt";
const NAVIGATION_VIEW: &str = "navigation";
const IMPORT_VIEW: &str = "import";
const CONTENTS_VIEW: &str = "contents";
const CONTENTS_BATCH: usize = 12;
const BOOK: &str = "book";
const PROGRESS: &str = "progress";
const STREAM: &str = "stream-book";
const MAX_BLOCK_BYTES: usize = 512 * 1024;
const PAGE_CHARS: usize = 28;

#[derive(Default)]
struct Reader {
    book: Option<Book>,
    page: usize,
    visible: bool,
    stream: Option<Stream>,
    block: usize,
    pending: Option<Pending>,
}

#[derive(Clone, Copy)]
struct Stream {
    slot: u8,
    blocks: usize,
}

struct Pending {
    id: String,
    stream: Stream,
    reserved: usize,
    last_chapter: Option<usize>,
}

fn cache_key(slot: u8) -> String {
    format!("cache-blocks:{slot}")
}

fn block_path(slot: u8, index: usize) -> Result<String, Error> {
    Ok(format!("{}/exreader-{slot}-{index}.txt", fs::plugin_dir()?))
}

fn read_block_data(stream: Stream, index: usize) -> Result<String, Error> {
    let path = block_path(stream.slot, index)?;
    String::from_utf8(fs::read_bytes(&path)?)
        .map_err(|_| Error::Invalid("正文缓存编码无效。".into()))
}

// Indexed blocks start with a NUL marker, which earlier imports rejected.
fn block_parts(data: &str) -> Option<(Option<usize>, &str, &str)> {
    let (header, text) = data.split_once('\n')?;
    if let Some(header) = header.strip_prefix('\0') {
        let (chapter, title) = header.split_once(':')?;
        Some((Some(chapter.parse().ok()?), title, text))
    } else {
        Some((None, header, text))
    }
}

fn read_block(id: &str, stream: Stream, index: usize) -> Result<Book, Error> {
    let data = read_block_data(stream, index)?;
    let (chapter, title, text) = block_parts(&data).ok_or_else(invalid_cache)?;
    let mut book = Book::new(id, text.to_owned());
    book.title = title.to_owned();
    book.chapter = chapter;
    Ok(book)
}

// Each chapter number covers a contiguous range, even if the chapter has many blocks.
fn chapter_start(stream: Stream, chapter: usize) -> Result<Option<usize>, Error> {
    let mut start = 0;
    let mut end = stream.blocks;
    while start < end {
        let middle = start + (end - start) / 2;
        let data = read_block_data(stream, middle)?;
        let number = block_parts(&data)
            .and_then(|parts| parts.0)
            .ok_or_else(invalid_cache)?;
        if number < chapter {
            start = middle + 1;
        } else {
            end = middle;
        }
    }
    if start == stream.blocks {
        return Ok(None);
    }
    let data = read_block_data(stream, start)?;
    let (number, _, _) = block_parts(&data).ok_or_else(invalid_cache)?;
    Ok((number == Some(chapter)).then_some(start))
}

fn legacy_chapter_start(
    stream: Stream,
    block: usize,
    title: &str,
    forward: bool,
) -> Result<Option<usize>, Error> {
    if forward {
        for index in block + 1..stream.blocks {
            let data = read_block_data(stream, index)?;
            if block_parts(&data).ok_or_else(invalid_cache)?.1 != title {
                return Ok(Some(index));
            }
        }
        return Ok(None);
    }

    let mut previous_title = None;
    let mut start = None;
    for index in (0..block).rev() {
        let data = read_block_data(stream, index)?;
        let (_, candidate, _) = block_parts(&data).ok_or_else(invalid_cache)?;
        match &previous_title {
            None if candidate == title => continue,
            None => previous_title = Some(candidate.to_owned()),
            Some(previous) if previous != candidate => break,
            Some(_) => {}
        }
        start = Some(index);
    }
    Ok(start)
}

fn cache_blocks(slot: u8) -> Result<usize, Error> {
    Ok(storage::get(&cache_key(slot))?
        .and_then(|n| n.parse().ok())
        .unwrap_or(0))
}

fn clear_cache(slot: u8) -> Result<(), Error> {
    let key = cache_key(slot);
    for index in (0..cache_blocks(slot)?).rev() {
        // API 1.19 permits truncating private files.
        fs::write_bytes(&block_path(slot, index)?, &[])?;
        storage::set(&key, &index.to_string())?;
    }
    storage::delete(&key)
}

struct Book {
    id: String,
    text: String,
    title: String,
    chapter: Option<usize>,
    pages: Vec<Range<usize>>,
}

impl Book {
    fn new(id: &str, text: String) -> Self {
        let mut pages = Vec::new();
        let mut start = 0;
        for (index, (offset, _)) in text.char_indices().enumerate() {
            if index > 0 && index % PAGE_CHARS == 0 {
                pages.push(start..offset);
                start = offset;
            }
        }
        pages.push(start..text.len());
        Self {
            id: id.into(),
            text,
            title: String::new(),
            chapter: None,
            pages,
        }
    }

    fn page(&self, index: usize) -> &str {
        self.text[self.pages[index].clone()].trim()
    }
}

impl Reader {
    fn refresh_status(&self) -> Result<(), Error> {
        host::refresh_view(NAVIGATION_VIEW);
        let Some(book) = self.book.as_ref().filter(|_| self.visible) else {
            host::remove_status_item(ITEM);
            let mut menu = vec![
                StatusMenuEntry::action("显示内容", "show-content"),
                StatusMenuEntry::action("导入 TXT…", "open"),
            ];
            if self.book.is_some() {
                menu.push(StatusMenuEntry::action("章节目录", "contents"));
            }
            return host::set_status_item_menu(
                E_BUTTON,
                &StatusItem {
                    text: "E".into(),
                    tooltip: None,
                    command: None,
                },
                &menu,
            );
        };

        // Removing the runtime menu restores the declared E button and its click command.
        host::remove_status_item(E_BUTTON);
        let progress = format!("{}/{}", self.page + 1, book.pages.len());
        let page = book.page(self.page);
        let item = StatusItem {
            text: format!("[{progress}] {page}"),
            tooltip: None,
            command: None,
        };
        host::set_status_item_menu(
            ITEM,
            &item,
            &[
                StatusMenuEntry::action("上一页", "previous"),
                StatusMenuEntry::action("下一页", "next"),
                StatusMenuEntry::action("上一章", "previous-chapter"),
                StatusMenuEntry::action("下一章", "next-chapter"),
                StatusMenuEntry::action("章节目录", "contents"),
                StatusMenuEntry::action("隐藏正文", "toggle"),
                StatusMenuEntry::Separator,
                StatusMenuEntry::action("打开 TXT…", "open"),
                StatusMenuEntry::action("如何修改快捷键", "shortcut-help"),
            ],
        )
    }

    fn move_to(&mut self, block: usize, page: usize, visible: bool) -> Result<(), Error> {
        let Some(current) = &self.book else {
            return host::reveal_view(IMPORT_VIEW);
        };
        let incoming = if block != self.block {
            let stream = self
                .stream
                .ok_or_else(|| Error::Invalid("正文段不存在。".into()))?;
            Some(read_block(&current.id, stream, block)?)
        } else {
            None
        };
        let book = incoming.as_ref().unwrap_or(current);
        let page = page.min(book.pages.len() - 1);
        let position = if self.stream.is_some() {
            format!("{block}:{page}")
        } else {
            page.to_string()
        };
        storage::set(
            PROGRESS,
            &format!("{}:{position}:{}", book.id, u8::from(visible)),
        )?;
        if let Some(book) = incoming {
            self.book = Some(book);
        }
        self.block = block;
        self.page = page;
        self.visible = visible;
        self.refresh_status()
    }

    fn turn(&mut self, forward: bool) -> Result<(), Error> {
        let Some(book) = &self.book else {
            return host::reveal_view(IMPORT_VIEW);
        };
        if !self.visible {
            return Ok(());
        }
        let count = self.stream.map_or(1, |stream| stream.blocks);
        let (block, page) = match (forward, self.page, self.block) {
            (true, page, block) if page + 1 < book.pages.len() => (block, page + 1),
            (true, _, block) if block + 1 < count => (block + 1, 0),
            (false, page, block) if page > 0 => (block, page - 1),
            (false, _, block) if block > 0 => (block - 1, usize::MAX),
            _ => return Ok(()),
        };
        self.move_to(block, page, true)
    }

    fn turn_chapter(&mut self, forward: bool) -> Result<(), Error> {
        let Some(book) = &self.book else {
            return host::reveal_view(IMPORT_VIEW);
        };
        let Some(stream) = self.stream.filter(|_| self.visible) else {
            return Ok(());
        };
        let target = if let Some(chapter) = book.chapter {
            let target = if forward {
                chapter.checked_add(1)
            } else {
                chapter.checked_sub(1)
            };
            match target {
                Some(target) => chapter_start(stream, target)?,
                None => None,
            }
        } else {
            legacy_chapter_start(stream, self.block, &book.title, forward)?
        };
        if let Some(block) = target {
            self.move_to(block, 0, true)?;
        }
        Ok(())
    }

    fn contents_page(&self, start: usize) -> Result<serde_json::Value, Error> {
        let (Some(book), Some(stream)) = (&self.book, self.stream) else {
            return Ok(serde_json::json!({ "entries": [] }));
        };
        let end = start.saturating_add(CONTENTS_BATCH).min(stream.blocks);
        let mut previous = None;
        let mut entries = Vec::new();
        for index in start.saturating_sub(1)..end {
            let data = read_block_data(stream, index)?;
            let (chapter, title, _) = block_parts(&data).ok_or_else(invalid_cache)?;
            let identity = (chapter, chapter.is_none().then(|| title.to_owned()));
            if index >= start && !title.is_empty() && previous.as_ref() != Some(&identity) {
                entries.push(serde_json::json!({ "block": index, "title": title }));
            }
            previous = Some(identity);
        }
        Ok(serde_json::json!({
            "book": book.id,
            "current": self.block,
            "entries": entries,
            "next": (end < stream.blocks).then_some(end),
        }))
    }

    fn handle_contents(&mut self, message: &str) -> Result<(), Error> {
        let request: serde_json::Value = serde_json::from_str(message)
            .map_err(|_| Error::Invalid("章节目录请求格式无效。".into()))?;
        let Some(key) = request["key"].as_str().filter(|key| key.len() <= 64) else {
            return Ok(());
        };
        let block = request["block"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok());
        let same_book = self
            .book
            .as_ref()
            .is_some_and(|book| request["book"].as_str() == Some(&book.id));
        let reply = match (request["op"].as_str(), block) {
            (Some("list"), Some(start)) if start == 0 || same_book => self.contents_page(start),
            (Some("jump"), Some(block))
                if same_book && self.stream.is_some_and(|stream| block < stream.blocks) =>
            {
                self.move_to(block, 0, true)
                    .map(|()| serde_json::json!({ "jumped": true }))
            }
            _ => Err(Error::Invalid("章节目录已失效，请重新打开。".into())),
        };
        let data = reply.unwrap_or_else(|error| serde_json::json!({ "error": error.to_string() }));
        host::post_view_message(
            CONTENTS_VIEW,
            &serde_json::json!({ "key": key, "data": data }).to_string(),
        )
    }

    fn receive(&mut self, id: &str, op: &str, data: &str) -> Result<(), Error> {
        if op == "begin" {
            let slot = self.stream.map_or(0, |stream| 1 - stream.slot);
            self.pending = Some(Pending {
                id: id.to_owned(),
                stream: Stream { slot, blocks: 0 },
                reserved: cache_blocks(slot)?,
                last_chapter: None,
            });
            return Ok(());
        }
        let pending = self
            .pending
            .as_mut()
            .filter(|pending| pending.id == id)
            .ok_or_else(|| Error::Invalid("导入会话已失效，请重新导入。".into()))?;
        let stream = pending.stream;
        match op {
            "block" => {
                let (chapter, title, text) =
                    block_parts(data).ok_or_else(|| Error::Invalid("正文段格式无效。".into()))?;
                if data.len() > MAX_BLOCK_BYTES
                    || title.chars().count() > 100
                    || text.trim().is_empty()
                    || title.contains('\0')
                    || text.contains('\0')
                    || match (pending.last_chapter, chapter) {
                        (Some(last), Some(chapter)) => chapter < last || chapter - last > 1,
                        (Some(_), None) => true,
                        (None, Some(chapter)) => stream.blocks != 0 || chapter > 1,
                        (None, None) => false,
                    }
                {
                    return Err(Error::Invalid("正文段为空或格式无效。".into()));
                }
                if stream.blocks == pending.reserved {
                    let reserved = pending.reserved + 1;
                    storage::set(&cache_key(stream.slot), &reserved.to_string())?;
                    pending.reserved = reserved;
                }
                fs::write_bytes(&block_path(stream.slot, stream.blocks)?, data.as_bytes())?;
                pending.stream.blocks += 1;
                pending.last_chapter = chapter;
            }
            "finish" => {
                if stream.blocks == 0 {
                    return Err(Error::Invalid("文件没有可显示的内容。".into()));
                }
                let book = read_block(id, stream, 0)?;
                storage::set(STREAM, &format!("{id}:{}:{}", stream.slot, stream.blocks))?;
                self.book = Some(book);
                self.stream = Some(stream);
                self.pending = None;
                self.block = 0;
                self.page = 0;
                self.visible = true;
                self.refresh_status()?;
                storage::delete(BOOK)?;
            }
            "abort" => self.pending = None,
            _ => return Err(Error::Invalid("未知导入操作。".into())),
        }
        Ok(())
    }
}

fn invalid_cache() -> Error {
    Error::Invalid("已保存的正文格式无效。".into())
}

impl Plugin for Reader {
    fn activate(&mut self, _ctx: &Context) -> Result<(), Error> {
        let saved_stream = storage::get(STREAM)?;
        let saved_book = storage::get(BOOK)?;
        let (id, legacy_text) = if let Some(saved) = &saved_stream {
            let (id, rest) = saved.split_once(':').ok_or_else(invalid_cache)?;
            let (slot, blocks) = rest.split_once(':').ok_or_else(invalid_cache)?;
            self.stream = Some(Stream {
                slot: slot
                    .parse::<u8>()
                    .ok()
                    .filter(|&slot| slot < 2)
                    .ok_or_else(invalid_cache)?,
                blocks: blocks
                    .parse::<usize>()
                    .ok()
                    .filter(|&n| n > 0)
                    .ok_or_else(invalid_cache)?,
            });
            (id, "")
        } else if let Some(saved) = &saved_book {
            saved.split_once('\n').ok_or_else(invalid_cache)?
        } else {
            return self.refresh_status();
        };

        let saved_progress = storage::get(PROGRESS)?;
        let mut progress = saved_progress
            .as_deref()
            .and_then(|value| value.strip_prefix(id)?.strip_prefix(':'))
            .unwrap_or("")
            .split(':');
        let number = |value: Option<&str>| {
            value
                .and_then(|value| value.parse::<usize>().ok())
                .unwrap_or(0)
        };
        let book = if let Some(stream) = self.stream {
            self.block = number(progress.next()).min(stream.blocks - 1);
            read_block(id, stream, self.block)?
        } else {
            Book::new(id, legacy_text.to_owned())
        };
        self.page = number(progress.next()).min(book.pages.len() - 1);
        self.visible = progress.next() != Some("0");
        self.book = Some(book);
        self.refresh_status()
    }

    fn run_command(
        &mut self,
        id: &str,
        _ctx: &Invocation,
        _arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        match id {
            "open" => host::reveal_view(IMPORT_VIEW)?,
            "status-click" if self.visible && self.book.is_some() => self.turn(true)?,
            "status-click" => host::reveal_view(IMPORT_VIEW)?,
            "contents" => host::reveal_view(CONTENTS_VIEW)?,
            "shortcut-help" => host::notify(
                NotificationLevel::Info,
                "Exreader 快捷键",
                "打开「设置 → 按键映射」，搜索 Exreader。右键点击对应动作，添加新快捷键，按需移除原快捷键，然后应用设置。",
            ),
            "toggle" => self.move_to(self.block, self.page, !self.visible)?,
            "show-content" => self.move_to(self.block, self.page, true)?,
            "previous" => self.turn(false)?,
            "next" => self.turn(true)?,
            "previous-chapter" => self.turn_chapter(false)?,
            "next-chapter" => self.turn_chapter(true)?,
            "clear" => {
                self.pending = None;
                storage::delete(BOOK)?;
                storage::delete(STREAM)?;
                self.book = None;
                self.stream = None;
                self.block = 0;
                self.page = 0;
                self.visible = false;
                self.refresh_status()?;
                storage::delete(PROGRESS)?;
                clear_cache(0)?;
                clear_cache(1)?;
            }
            _ => return Err(Error::NotFound(id.into())),
        }
        Ok(None)
    }
}

impl Views for Reader {
    fn render(
        &mut self,
        view: &str,
        _viewport: Option<Viewport>,
        _ctx: &Invocation,
    ) -> Result<View, Error> {
        if view != NAVIGATION_VIEW {
            return Ok(View::message("Exreader"));
        }
        let current = self.book.as_ref().filter(|_| self.visible);
        let message = match (&self.book, current) {
            (_, Some(book)) if !book.title.is_empty() => book.title.as_str(),
            (_, Some(_)) => "",
            (Some(_), None) => "正文已隐藏",
            (None, None) => "尚未导入 TXT",
        };
        let mut panel = View::message(message);
        let page_enabled = current.is_some();
        let chapter_enabled = page_enabled && self.stream.is_some();
        panel.toolbar = vec![
            Button::new("previous", "上一页").enabled(page_enabled),
            Button::new("next", "下一页").enabled(page_enabled),
            Button::new("previous-chapter", "上一章").enabled(chapter_enabled),
            Button::new("next-chapter", "下一章").enabled(chapter_enabled),
        ];
        if let Some(book) = current {
            panel.status = Some(format!(
                "当前段第 {} / {} 页",
                self.page + 1,
                book.pages.len()
            ));
        }
        Ok(panel)
    }

    fn handle(&mut self, view: &str, event: ViewEvent, ctx: &Invocation) -> Result<(), Error> {
        if view == NAVIGATION_VIEW {
            if let ViewEvent::Button(id) = event
                && matches!(
                    id.as_str(),
                    "previous" | "next" | "previous-chapter" | "next-chapter"
                )
                && self.visible
            {
                self.run_command(&id, ctx, None)?;
            }
            return Ok(());
        }
        let ViewEvent::Message(message) = event else {
            return Ok(());
        };
        if view == CONTENTS_VIEW {
            return self.handle_contents(&message);
        }
        if view == IMPORT_VIEW
            && let Some((request, payload)) = message.split_once('\n')
            && let Some((id, sequence)) = request.split_once(':')
            && id.len() == 32
            && id.bytes().all(|b| b.is_ascii_hexdigit())
            && sequence.parse::<u64>().is_ok()
            && let Some((op, data)) = payload.split_once('\n')
        {
            let reply = match self.receive(id, op, data) {
                Ok(()) => "ok".to_owned(),
                Err(error) => format!("导入失败：{error}"),
            };
            host::post_view_message(view, &format!("{request}\n{reply}"))?;
        }
        Ok(())
    }
}

register_plugin!(Reader, views);

#[cfg(test)]
mod tests {
    use super::*;
    use openidea_plugin::mock::MockHost;

    const ID: &str = "12345678901234567890123456789012";

    #[test]
    fn streams_chapters_and_restores_the_hidden_position() {
        let host = MockHost::install();
        let ctx = host.invocation();
        let mut reader = Reader::default();
        for (seq, payload) in [
            "begin\n",
            "block\n第一章\n第一章 开始",
            "block\n第二章\n第二章 继续",
            "finish\n",
        ]
        .into_iter()
        .enumerate()
        {
            reader
                .handle(
                    IMPORT_VIEW,
                    ViewEvent::Message(format!("{ID}:{seq}\n{payload}")),
                    &ctx,
                )
                .unwrap();
            assert_eq!(
                host.view_messages().last().unwrap().1,
                format!("{ID}:{seq}\nok")
            );
        }
        assert!(host.status_items()[ITEM].text.ends_with("第一章 开始"));
        reader.turn(true).unwrap();
        assert!(host.status_items()[ITEM].text.ends_with("第二章 继续"));
        reader.turn(false).unwrap();
        assert!(host.status_items()[ITEM].text.ends_with("第一章 开始"));
        reader.turn(true).unwrap();
        reader.run_command("toggle", &ctx, None).unwrap();
        assert!(!host.status_items().contains_key(ITEM));

        let mut restored = Reader::default();
        restored
            .activate(&host.context("ayajirinko.exreader"))
            .unwrap();
        restored.run_command("toggle", &ctx, None).unwrap();
        assert!(host.status_items()[ITEM].text.ends_with("第二章 继续"));
        restored.run_command("clear", &ctx, None).unwrap();
        assert!(!host.status_items().contains_key(ITEM));
        assert!(host.storage().is_empty());
        assert!(
            fs::read_bytes(&block_path(0, 1).unwrap())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn opens_import_dialog_and_jumps_between_chapters_with_identical_titles() {
        let host = MockHost::install();
        let ctx = host.invocation();
        let mut reader = Reader::default();
        reader.run_command("open", &ctx, None).unwrap();
        assert_eq!(host.revealed_views(), [IMPORT_VIEW]);

        reader.receive(ID, "begin", "").unwrap();
        for block in [
            "\0\u{31}:番外\n第一段",
            "\0\u{31}:番外\n续页",
            "\0\u{32}:番外\n另一个章节",
        ] {
            reader.receive(ID, "block", block).unwrap();
        }
        reader.receive(ID, "finish", "").unwrap();
        reader.run_command("next", &ctx, None).unwrap();
        assert_eq!(reader.block, 1);
        // The first chapter has no preceding chapter.
        reader.run_command("previous-chapter", &ctx, None).unwrap();
        assert_eq!(reader.block, 1);
        reader.run_command("next-chapter", &ctx, None).unwrap();
        assert_eq!((reader.block, reader.page), (2, 0));
        reader.run_command("next-chapter", &ctx, None).unwrap();
        assert_eq!(reader.block, 2);
        reader.run_command("previous-chapter", &ctx, None).unwrap();
        assert_eq!((reader.block, reader.page), (0, 0));
    }

    #[test]
    fn contents_lists_each_chapter_once_and_jumps_to_the_selected_start() {
        let host = MockHost::install();
        let ctx = host.invocation();
        let mut reader = Reader::default();
        reader.run_command("contents", &ctx, None).unwrap();
        assert_eq!(host.revealed_views(), [CONTENTS_VIEW]);
        assert_eq!(
            reader.contents_page(0).unwrap()["entries"],
            serde_json::json!([])
        );

        reader.receive(ID, "begin", "").unwrap();
        for _ in 0..CONTENTS_BATCH + 1 {
            reader.receive(ID, "block", "\0\u{31}:番外\n正文").unwrap();
        }
        reader.receive(ID, "block", "\0\u{32}:番外\n后续").unwrap();
        reader.receive(ID, "finish", "").unwrap();

        let first = reader.contents_page(0).unwrap();
        assert_eq!(
            first["entries"],
            serde_json::json!([{ "block": 0, "title": "番外" }])
        );
        assert_eq!(first["next"], CONTENTS_BATCH);
        let second = reader.contents_page(CONTENTS_BATCH).unwrap();
        assert_eq!(
            second["entries"],
            serde_json::json!([{ "block": CONTENTS_BATCH + 1, "title": "番外" }])
        );
        assert!(second["next"].is_null());

        let jump = serde_json::json!({ "key": "test", "op": "jump", "book": ID, "block": CONTENTS_BATCH + 1 });
        reader
            .handle(CONTENTS_VIEW, ViewEvent::Message(jump.to_string()), &ctx)
            .unwrap();
        assert_eq!((reader.block, reader.page), (CONTENTS_BATCH + 1, 0));
        assert!(host.status_items()[ITEM].text.ends_with("后续"));
        let messages = host.view_messages();
        let reply = &messages.last().unwrap().1;
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(reply).unwrap()["data"]["jumped"],
            true
        );
    }

    #[test]
    fn status_click_advances_visible_text_and_opens_import_otherwise() {
        let host = MockHost::install();
        let ctx = host.invocation();
        let mut reader = Reader::default();
        reader.run_command("status-click", &ctx, None).unwrap();
        assert_eq!(host.revealed_views(), [IMPORT_VIEW]);

        reader.receive(ID, "begin", "").unwrap();
        reader.receive(ID, "block", "第一章\n第一页").unwrap();
        reader.receive(ID, "block", "第二章\n第二页").unwrap();
        reader.receive(ID, "finish", "").unwrap();
        reader.run_command("status-click", &ctx, None).unwrap();
        assert_eq!(reader.block, 1);
        reader.run_command("status-click", &ctx, None).unwrap();
        assert_eq!(host.revealed_views(), [IMPORT_VIEW]);

        reader.run_command("toggle", &ctx, None).unwrap();
        reader.run_command("status-click", &ctx, None).unwrap();
        assert_eq!(reader.block, 1);
        assert_eq!(host.revealed_views(), [IMPORT_VIEW, IMPORT_VIEW]);
    }

    #[test]
    fn hidden_e_menu_restores_content_without_moving_the_page() {
        let host = MockHost::install();
        let ctx = host.invocation();
        let mut reader = Reader::default();
        reader
            .activate(&host.context("ayajirinko.exreader"))
            .unwrap();
        let basic_menu = vec![
            StatusMenuEntry::action("显示内容", "show-content"),
            StatusMenuEntry::action("导入 TXT…", "open"),
        ];
        assert_eq!(host.status_menu(E_BUTTON), basic_menu);

        reader.receive(ID, "begin", "").unwrap();
        reader
            .receive(
                ID,
                "block",
                &format!("第一章\n{}续页", "文".repeat(PAGE_CHARS)),
            )
            .unwrap();
        reader.receive(ID, "finish", "").unwrap();
        assert!(!host.status_items().contains_key(E_BUTTON));
        reader.run_command("status-click", &ctx, None).unwrap();
        reader.run_command("toggle", &ctx, None).unwrap();
        let mut menu = basic_menu.clone();
        menu.push(StatusMenuEntry::action("章节目录", "contents"));
        assert_eq!(host.status_menu(E_BUTTON), menu);
        reader.run_command("show-content", &ctx, None).unwrap();
        assert_eq!(reader.page, 1);
        assert_eq!(host.status_items()[ITEM].text, "[2/2] 续页");
        assert!(!host.status_items().contains_key(E_BUTTON));

        reader.run_command("clear", &ctx, None).unwrap();
        assert_eq!(host.status_menu(E_BUTTON), basic_menu);
    }

    #[test]
    fn right_sidebar_buttons_navigate_the_current_book() {
        let host = MockHost::install();
        let ctx = host.invocation();
        let mut reader = Reader::default();
        let panel = reader.render(NAVIGATION_VIEW, None, &ctx).unwrap();
        assert_eq!(panel.toolbar.len(), 4);
        assert!(panel.toolbar.iter().all(|button| !button.enabled));

        reader.receive(ID, "begin", "").unwrap();
        reader
            .receive(
                ID,
                "block",
                &format!("\0\u{31}:第一章\n{}续页", "文".repeat(PAGE_CHARS)),
            )
            .unwrap();
        reader
            .receive(ID, "block", "\0\u{32}:第二章\n正文")
            .unwrap();
        reader.receive(ID, "finish", "").unwrap();
        let panel = reader.render(NAVIGATION_VIEW, None, &ctx).unwrap();
        assert!(panel.toolbar.iter().all(|button| button.enabled));
        for (action, expected) in [
            ("next", (0, 1)),
            ("previous", (0, 0)),
            ("next-chapter", (1, 0)),
            ("previous-chapter", (0, 0)),
        ] {
            reader
                .handle(NAVIGATION_VIEW, ViewEvent::Button(action.into()), &ctx)
                .unwrap();
            assert_eq!((reader.block, reader.page), expected);
        }
        reader.run_command("toggle", &ctx, None).unwrap();
        reader
            .handle(NAVIGATION_VIEW, ViewEvent::Button("next".into()), &ctx)
            .unwrap();
        assert_eq!((reader.block, reader.page), (0, 0));
    }

    #[test]
    fn existing_streams_use_the_saved_chapter_titles() {
        let _host = MockHost::install();
        let mut reader = Reader::default();
        reader.receive(ID, "begin", "").unwrap();
        for block in ["第一章\n首段", "第一章\n续段", "第二章\n第二章正文"] {
            reader.receive(ID, "block", block).unwrap();
        }
        reader.receive(ID, "finish", "").unwrap();
        reader.turn_chapter(true).unwrap();
        assert_eq!(reader.block, 2);
        reader.turn_chapter(false).unwrap();
        assert_eq!(reader.block, 0);
    }

    #[test]
    fn imports_more_than_the_old_limit_and_preserves_current_book_on_failure() {
        let host = MockHost::install();
        let mut reader = Reader::default();
        let large_block = format!("第一章\n{}", "中".repeat(90_000));
        reader.receive(ID, "begin", "").unwrap();
        for _ in 0..9 {
            reader.receive(ID, "block", &large_block).unwrap();
        }
        reader.receive(ID, "finish", "").unwrap();
        assert_eq!(reader.stream.unwrap().blocks, 9);
        let label = host.status_items()[ITEM].text.clone();
        assert!(label.len() <= 128);

        reader.receive("next", "begin", "").unwrap();
        assert!(reader.receive("next", "block", "标题\n\0").is_err());
        assert!(reader.receive("next", "finish", "").is_err());
        assert_eq!(host.status_items()[ITEM].text, label);
        assert!(host.storage()[STREAM].starts_with(ID));
    }

    #[test]
    fn old_imports_keep_their_position_after_upgrade_and_next_restart() {
        let host = MockHost::install();
        storage::set(BOOK, &format!("{ID}\n{}下一页", "中".repeat(PAGE_CHARS))).unwrap();
        storage::set(PROGRESS, &format!("{ID}:1:0")).unwrap();
        let mut reader = Reader::default();
        let ctx = host.invocation();
        reader
            .activate(&host.context("ayajirinko.exreader"))
            .unwrap();
        assert!(!host.status_items().contains_key(ITEM));
        reader.run_command("toggle", &ctx, None).unwrap();
        assert_eq!(host.status_items()[ITEM].text, "[2/2] 下一页");

        let mut restarted = Reader::default();
        restarted
            .activate(&host.context("ayajirinko.exreader"))
            .unwrap();
        assert_eq!(host.status_items()[ITEM].text, "[2/2] 下一页");
    }
}
