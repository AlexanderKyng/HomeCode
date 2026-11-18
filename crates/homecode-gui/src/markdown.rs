use iced::font::Family;
use iced::widget::{column, container, text};
use iced::{Element, Font, Length};

use crate::theme::{self, Palette};

#[derive(Debug, Clone, PartialEq, Eq)]
enum Block {
    Heading { level: u8, text: String },
    Code { lang: String, code: String },
    ListItem { marker: String, text: String },
    Paragraph(String),
}

pub fn render_markdown<'a, M: 'a>(source: &str, p: Palette) -> Element<'a, M> {
    let blocks = parse_blocks(source);
    let mut col = column![].spacing(8).width(Length::Fill);

    for block in blocks {
        match block {
            Block::Heading {
                level,
                text: content,
            } => {
                let size = match level {
                    1 => 18.0,
                    2 => 16.0,
                    _ => 14.5,
                };
                col = col.push(text(content).size(size).color(p.ink));
            }
            Block::Code { lang, code } => {
                let mut code_col = column![].spacing(4).width(Length::Fill);
                if !lang.is_empty() {
                    code_col = code_col.push(text(lang).size(11).color(p.muted));
                }
                code_col = code_col.push(
                    text(code)
                        .size(12.5)
                        .font(Font {
                            family: Family::Monospace,
                            ..Font::DEFAULT
                        })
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
                    iced::widget::row![
                        text(marker).size(13.5).color(p.muted),
                        text(item).size(13.5).color(p.ink).width(Length::Fill),
                    ]
                    .spacing(8)
                    .width(Length::Fill),
                );
            }
            Block::Paragraph(content) => {
                col = col.push(text(content).size(13.5).color(p.ink).width(Length::Fill));
            }
        }
    }

    col.into()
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

        if trimmed.is_empty() {
            flush_para(&mut blocks, &mut para_buf);
            continue;
        }

        if let Some((level, title)) = parse_heading(trimmed) {
            flush_para(&mut blocks, &mut para_buf);
            blocks.push(Block::Heading {
                level,
                text: title.to_string(),
            });
            continue;
        }

        if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            flush_para(&mut blocks, &mut para_buf);
            blocks.push(Block::ListItem {
                marker: "•".to_string(),
                text: strip_basic_inline(rest),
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

fn parse_heading(line: &str) -> Option<(u8, &str)> {
    let hashes = line.bytes().take_while(|&b| b == b'#').count();
    if hashes == 0 || hashes > 4 {
        return None;
    }
    let rest = line[hashes..].strip_prefix(' ')?;
    Some((hashes as u8, rest.trim()))
}

fn strip_basic_inline(s: &str) -> String {
    s.replace("**", "")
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
                text: "Fast engine".to_string()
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
