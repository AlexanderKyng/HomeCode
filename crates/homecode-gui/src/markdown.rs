use iced::font::{Family, Weight};
use iced::widget::text::{Span, Wrapping};
use iced::widget::{column, container, rich_text, row, text};
use iced::{Element, Font, Length};

use crate::theme::{self, Palette};

#[derive(Debug, Clone, PartialEq, Eq)]
enum Block {
    Heading { level: u8, text: String },
    Code { lang: String, code: String },
    ListItem { marker: String, text: String },
    Quote(String),
    Rule,
    Paragraph(String),
}

pub fn render_markdown<'a, M: 'a + Clone + 'static>(source: &str, p: Palette) -> Element<'a, M> {
    let blocks = parse_blocks(source);
    let mut col = column![].spacing(9).width(Length::Fill);

    for block in blocks {
        match block {
            Block::Heading {
                level,
                text: content,
            } => {
                let size = match level {
                    1 => 20.0,
                    2 => 17.5,
                    3 => 15.5,
                    _ => 14.5,
                };
                col = col.push(
                    text(content)
                        .size(size)
                        .font(Font {
                            family: Family::Name("Montserrat"),
                            weight: Weight::Bold,
                            ..Font::DEFAULT
                        })
                        .color(p.ink),
                );
            }
            Block::Code { lang, code } => {
                let mut code_col = column![].spacing(5).width(Length::Fill);
                if !lang.is_empty() {
                    code_col = code_col.push(text(lang).size(11).color(p.muted));
                }
                code_col = code_col.push(
                    text(code)
                        .size(12.0)
                        .font(mono_font())
                        .wrapping(Wrapping::WordOrGlyph)
                        .color(p.ink),
                );
                col = col.push(
                    container(code_col)
                        .padding([10, 12])
                        .width(Length::Fill)
                        .style(move |_| theme::surface(p.code_bg, p.border, 10.0)),
                );
            }
            Block::ListItem { marker, text: item } => {
                col = col.push(
                    row![
                        text(marker).size(14.0).color(p.muted),
                        inline_text(item, 14.0, p),
                    ]
                    .spacing(8)
                    .width(Length::Fill),
                );
            }
            Block::Quote(content) => {
                col = col.push(
                    container(text(content).size(13.5).color(p.muted).width(Length::Fill))
                        .padding([2, 12])
                        .width(Length::Fill)
                        .style(move |_| container::Style {
                            border: iced::Border {
                                color: p.border,
                                width: 1.0,
                                radius: 0.0.into(),
                            },
                            ..Default::default()
                        }),
                );
            }
            Block::Rule => {
                col = col.push(
                    container(text("").size(1))
                        .width(Length::Fill)
                        .height(1)
                        .style(move |_| theme::plain_bg(p.border)),
                );
            }
            Block::Paragraph(content) => {
                col = col.push(inline_text(content, 14.0, p));
            }
        }
    }

    col.into()
}

fn mono_font() -> Font {
    Font {
        family: Family::Monospace,
        ..Font::DEFAULT
    }
}

fn inline_text<'a, M: 'a + Clone + 'static>(
    content: String,
    size: f32,
    p: Palette,
) -> Element<'a, M> {
    let spans = parse_inline::<M>(&content, p);
    if spans.is_empty() {
        return text("").size(size).into();
    }
    rich_text(spans)
        .size(size)
        .width(Length::Fill)
        .wrapping(Wrapping::WordOrGlyph)
        .into()
}

fn parse_inline<M: Clone + 'static>(content: &str, p: Palette) -> Vec<Span<'static, M, Font>> {
    let mut spans = Vec::new();
    let mut remaining = content;
    while !remaining.is_empty() {
        let code_start = remaining.find('`');
        let bold_start = remaining.find("**");
        let next = match (code_start, bold_start) {
            (Some(a), Some(b)) if a <= b => Some((a, true)),
            (None, Some(b)) => Some((b, false)),
            (Some(a), None) => Some((a, true)),
            (Some(_), Some(b)) => Some((b, false)),
            (None, None) => None,
        };
        let Some((index, is_code)) = next else {
            spans.push(Span::new(remaining.to_string()).color(p.ink));
            break;
        };
        if index > 0 {
            spans.push(Span::new(remaining[..index].to_string()).color(p.ink));
        }
        let rest = &remaining[index..];
        if is_code {
            if let Some(end) = rest[1..].find('`') {
                let inner = &rest[1..1 + end];
                spans.push(Span::new(inner.to_string()).font(mono_font()).color(p.ink));
                remaining = &rest[2 + end..];
            } else {
                spans.push(Span::new(rest.to_string()).color(p.ink));
                break;
            }
        } else if let Some(end) = rest[2..].find("**") {
            let inner = &rest[2..2 + end];
            spans.push(
                Span::new(inner.to_string())
                    .font(Font {
                        weight: Weight::Bold,
                        ..Font::DEFAULT
                    })
                    .color(p.ink),
            );
            remaining = &rest[4 + end..];
        } else {
            spans.push(Span::new(rest.to_string()).color(p.ink));
            break;
        }
    }
    spans
}

fn parse_blocks(source: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut para_buf = Vec::<&str>::new();
    let mut in_code = false;
    let mut code_lang = String::new();
    let mut code_lines = Vec::<&str>::new();

    let flush_para = |blocks: &mut Vec<Block>, buf: &mut Vec<&str>| {
        if !buf.is_empty() {
            blocks.push(Block::Paragraph(buf.join("\n")));
            buf.clear();
        }
    };

    for line in source.lines() {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("```") {
            if in_code {
                blocks.push(Block::Code {
                    lang: std::mem::take(&mut code_lang),
                    code: code_lines.join("\n"),
                });
                code_lines.clear();
                in_code = false;
            } else {
                flush_para(&mut blocks, &mut para_buf);
                in_code = true;
                code_lang = rest.trim().to_string();
            }
            continue;
        }

        if in_code {
            code_lines.push(line);
            continue;
        }

        if trimmed.trim().is_empty() {
            flush_para(&mut blocks, &mut para_buf);
            continue;
        }

        if trimmed == "---" || trimmed == "***" {
            flush_para(&mut blocks, &mut para_buf);
            blocks.push(Block::Rule);
            continue;
        }

        if let Some((level, title)) = parse_heading(trimmed) {
            flush_para(&mut blocks, &mut para_buf);
            blocks.push(Block::Heading {
                level,
                text: strip_basic_inline(title),
            });
            continue;
        }

        if let Some(rest) = trimmed.strip_prefix("> ") {
            flush_para(&mut blocks, &mut para_buf);
            blocks.push(Block::Quote(strip_basic_inline(rest)));
            continue;
        }

        if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            flush_para(&mut blocks, &mut para_buf);
            blocks.push(Block::ListItem {
                marker: "•".to_string(),
                text: rest.to_string(),
            });
            continue;
        }

        if let Some((num, rest)) = parse_ordered_item(trimmed) {
            flush_para(&mut blocks, &mut para_buf);
            blocks.push(Block::ListItem {
                marker: format!("{num}."),
                text: rest,
            });
            continue;
        }

        para_buf.push(line);
    }

    if in_code {
        blocks.push(Block::Code {
            lang: code_lang,
            code: code_lines.join("\n"),
        });
    }
    flush_para(&mut blocks, &mut para_buf);
    blocks
}

fn parse_ordered_item(line: &str) -> Option<(u32, String)> {
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    let rest = line[digits..].strip_prefix(". ")?.trim();
    line[..digits]
        .parse::<u32>()
        .ok()
        .map(|n| (n, rest.to_string()))
}

fn parse_heading(line: &str) -> Option<(u8, &str)> {
    let hashes = line.bytes().take_while(|&b| b == b'#').count();
    if hashes == 0 || hashes > 4 {
        return None;
    }
    let rest = line[hashes..].strip_prefix(' ')?;
    Some((hashes as u8, rest.trim()))
}

fn strip_basic_inline(s: &str) -> String {
    s.replace("**", "").replace('`', "")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_headings_lists_and_fenced_code() {
        let md = "# Summary\n- **Fast** engine\n```rust\nlet x = 1;\n```\nDone.";
        let blocks = parse_blocks(md);
        assert_eq!(blocks.len(), 4);
        assert!(matches!(blocks[0], Block::Heading { level: 1, .. }));
        assert_eq!(
            blocks[1],
            Block::ListItem {
                marker: "•".to_string(),
                text: "**Fast** engine".to_string()
            }
        );
        assert_eq!(
            blocks[2],
            Block::Code {
                lang: "rust".to_string(),
                code: "let x = 1;".to_string()
            }
        );
        assert_eq!(blocks[3], Block::Paragraph("Done.".to_string()));
    }
}
