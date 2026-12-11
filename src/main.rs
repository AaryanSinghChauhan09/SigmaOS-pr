#![forbid(unsafe_code)]
use sigmaos_pr::{paginate, PrOpts};
use std::env;
use std::fs;
use std::io::{self, Read};
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "--version") {
        println!("Usage: pr [OPTION]... [FILE]...\n\nPaginate or columnate FILE(s) for printing.\n\nMandatory arguments to long options are mandatory for short options too.\n  +FIRST_PAGE[:LAST_PAGE], --pages=FIRST_PAGE[:LAST_PAGE]\n                        begin [stop] printing with page FIRST_[LAST_]PAGE\n  -COLUMN, --columns=COLUMN\n                        output COLUMN columns and print columns down,\n                        unless -a is used. Balance number of lines in the\n                        columns on each page\n  -a, --across            print columns across rather than down, used\n                        together with -COLUMN\n  -c, --show-control-chars  use hat notation (^G) and octal backslash notation\n  -d, --double-space      double space the output\n  -D, --date-format=FORMAT  use FORMAT for the header date\n  -e[CHAR[WIDTH]], --expand-tabs[=CHAR[WIDTH]]\n                        expand input CHARs (TABs) to tab WIDTH (8)\n  -F, -f, --form-feed     use form feeds instead of newlines to separate\n                        pages (by a 3-line page header with -F or a 5-line\n                        header and trailer without -F)\n  -h, --header            use a centered header instead of a plain first page\n                        header\n  -i[CHAR[WIDTH]], --output-tabs[=CHAR[WIDTH]]\n                        replace spaces with CHARs (TABs) to tab WIDTH (8)\n  -l, --length=PAGE_LENGTH  set the page length to PAGE_LENGTH (66) lines\n                        (default number of lines of text 56, and with -F 63).\n                        implies -t if PAGE_LENGTH <= 10\n  -m, --merge             print all files in parallel, one in each column,\n                        truncate lines, but join lines of full length\n  -n[SEP[DIGITS]], --number-lines[=SEP[DIGITS]]\n                        number lines, use DIGITS (5) digits, then SEP (TAB),\n                        default counting starts with 1st line of input file\n  -N, --no-file-warning   suppress warning when a file cannot be opened\n  -o[CHAR[WIDTH]], --output-tabs[=CHAR[WIDTH]]\n                        like -i, but only replace leading white space\n  -r, --no-file-warning   (deprecated; same as -N)\n  -s[CHAR], --separator[=CHAR]\n                        separate columns by a single character, default for\n                        CHAR is the <TAB> character without -w and 'no char'\n                        with -w. -s[CHAR] turns off line truncation of all\n                        3 column options (COLUMN|a -COLUMN|-m) except -w is\n                        set\n  -S[STRING], --sep-string[=STRING]\n                        separate columns by STRING,\n                        without -S: Default separator <TAB>\n                        with -S:  No separator\n  -t, --omit-header       eliminate page headers and trailers\n  -T, --omit-pagination   eliminate page headers and trailers,\n                        set page length to 0\n  -v, --show-nonprinting  use octal backslash notation\n  -w, --width=PAGE_WIDTH  set page width to PAGE_WIDTH (72) characters for\n                        multiple text-column output only, -s[CHAR] turns\n                        off (72)\n  -W, --page-width=PAGE_WIDTH\n                        set page width to PAGE_WIDTH (72) characters always,\n                        truncate lines, except -J option is set, no\n                        interference with -S or -s\n  -x, --no-headers        display no headers or trailers\n      --help        display this help and exit\n      --version     output version information and exit");
        return ExitCode::SUCCESS;
    }
    if args.iter().any(|a| a == "--version") {
        println!("pr (SigmaOS) 0.1.0");
        return ExitCode::SUCCESS;
    }
    let mut o = PrOpts::default();
    let mut files: Vec<String> = Vec::new();
    for a in &args {
        match a.as_str() {
            "-d" | "--double-space" => o.double_space = true,
            "-h" | "--header" => o.header = true,
            "-t" | "--omit-header" | "-T" | "--omit-pagination" | "-x" | "--no-headers" => {
                o.header = false;
                o.omit_header = true;
            }
            "-n" => o.number_lines = true,
            "-l" | "--length" => {
                if let Some(v) = a.strip_prefix("-l") {
                    if !v.is_empty() {
                        o.page_length = v.parse().unwrap_or(66);
                    }
                }
            }
            s if s.starts_with("--length=") => o.page_length = s[9..].parse().unwrap_or(66),
            "-COLUMN" => {}
            s if s.starts_with('-')
                && s.len() > 1
                && s[1..].chars().next().unwrap().is_ascii_digit() =>
            {
                // -COLUMN
                o.columns = s[1..].parse().unwrap_or(1);
            }
            s if s.starts_with('+') => {
                // +FIRST:LAST
                let spec = &s[1..];
                let parts: Vec<&str> = spec.split(':').collect();
                let first = parts[0].parse().unwrap_or(1);
                let last = parts
                    .get(1)
                    .and_then(|l| l.parse().ok())
                    .unwrap_or(usize::MAX);
                o.pages = Some((first, last));
            }
            s if s.starts_with('-') && s.len() > 1 => {}
            _ => files.push(a.clone()),
        }
    }
    let mut lines: Vec<String> = Vec::new();
    if files.is_empty() {
        let mut d = String::new();
        let _ = io::stdin().read_to_string(&mut d);
        lines = d.lines().map(|l| l.to_string()).collect();
    } else {
        for f in &files {
            match fs::read_to_string(f) {
                Ok(c) => lines.extend(c.lines().map(|l| l.to_string())),
                Err(e) => {
                    eprintln!("pr: {}: {}", f, e);
                    return ExitCode::from(1);
                }
            }
        }
    }
    for l in paginate(&lines, &o) {
        println!("{l}");
    }
    ExitCode::SUCCESS
}
