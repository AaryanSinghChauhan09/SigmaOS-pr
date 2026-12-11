//! pr — convert text files for printing (paginate with headers).
#![forbid(unsafe_code)]

/// Page layout options.
#[derive(Debug, Clone)]
pub struct PrOpts {
    pub pages: Option<(usize, usize)>, // +FIRST:LAST or -FIRST,-LAST
    pub columns: usize,
    pub double_space: bool,
    pub header: bool,
    pub number_lines: bool,
    pub page_length: usize,
    pub page_width: usize,
    pub omit_header: bool,
    pub indent: usize,
}

impl Default for PrOpts {
    fn default() -> Self {
        Self {
            pages: None,
            columns: 1,
            double_space: false,
            header: true,
            number_lines: false,
            page_length: 66,
            page_width: 72,
            omit_header: false,
            indent: 0,
        }
    }
}

/// Paginate input lines into pages.
pub fn paginate(lines: &[String], opts: &PrOpts) -> Vec<String> {
    let (first, last) = opts.pages.unwrap_or((1, usize::MAX));
    let header_lines = if opts.header && !opts.omit_header {
        5
    } else {
        0
    };
    let body_lines = opts.page_length.saturating_sub(header_lines + 5); // 5 = footer/trailer
    let mut out = Vec::new();
    let mut page_num = 0usize;
    let mut line_num = 0usize;
    let mut body_on_page = 0usize;
    let indent = " ".repeat(opts.indent);
    for line in lines {
        if body_on_page == 0 {
            page_num += 1;
            if page_num < first {
                continue;
            }
            if page_num > last {
                break;
            }
            if opts.header {
                out.push(String::new());
                out.push(format!(
                    "{}Page {}",
                    " ".repeat(opts.page_width / 2),
                    page_num
                ));
                out.push(" ".repeat(opts.page_width));
                out.push(String::new());
            }
            line_num = 0;
        }
        line_num += 1;
        body_on_page += 1;
        let numbered = if opts.number_lines {
            format!("{:>5}{}", line_num, line)
        } else {
            line.clone()
        };
        out.push(format!("{indent}{numbered}"));
        if opts.double_space {
            out.push(String::new());
            body_on_page += 1;
        }
        if body_on_page >= body_lines {
            // finish page
            while body_on_page < body_lines {
                out.push(String::new());
                body_on_page += 1;
            }
            out.push(String::new());
            body_on_page = 0;
        }
    }
    out
}
