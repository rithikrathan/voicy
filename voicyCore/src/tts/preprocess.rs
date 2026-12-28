//! Text preprocessing helpers for TTS input.

pub fn strip_markdown(text: &str) -> String {
    let mut out = String::new();
    let mut in_code_block = false;

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            in_code_block = !in_code_block;
            continue;
        }
        if in_code_block {
            continue;
        }
        // Skip headers, blockquotes, bullets
        let mut clean_line = trimmed;
        while clean_line.starts_with('#') {
            clean_line = clean_line.trim_start_matches('#').trim_start();
        }
        if clean_line.starts_with('>') {
            clean_line = clean_line.trim_start_matches('>').trim_start();
        }
        if clean_line.starts_with("- ")
            || clean_line.starts_with("* ")
            || clean_line.starts_with("+ ")
        {
            clean_line = &clean_line[2..];
        }

        // Filter out formatting markers: ` * _ ~
        let mut line_buf = String::new();
        for c in clean_line.chars() {
            match c {
                '`' | '*' | '_' | '~' => continue,
                _ => line_buf.push(c),
            }
        }

        if !line_buf.trim().is_empty() {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(line_buf.trim());
        }
    }

    let final_text = out.trim().to_string();
    if !final_text.is_empty() && !final_text.ends_with(['.', '!', '?']) {
        format!("{}.", final_text)
    } else {
        final_text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_markdown_formatting_and_code_blocks() {
        let input =
            "# Title\n\n> quote **bold** _italic_ `code`\n- item one\n```\ncode block\n```\nDone!";
        assert_eq!(
            strip_markdown(input),
            "Title quote bold italic code item one Done!"
        );
    }

    #[test]
    fn adds_trailing_period_to_plain_text() {
        assert_eq!(strip_markdown("hello *world*"), "hello world.");
        assert_eq!(strip_markdown("already done?"), "already done?");
        assert_eq!(strip_markdown("```\nonly code\n```"), "");
    }
}
