//! Faithful port of GNU coreutils 9.4 pr(1): pr.c — page/column
//! formatter with getopt_long (RETURN_IN_ORDER), stored-column
//! balancing, form-feed handling, header/date formatting via nstrftime.
#![allow(unsafe_code)]
// SAFETY: unsafe is confined to libc FFI (locale/errno/stdio/fs),
// matching the established SigmaOS port pattern.

use std::sync::OnceLock;

extern "C" {
    fn mbrtowc(
        pwc: *mut libc::wchar_t,
        s: *const libc::c_char,
        n: usize,
        ps: *mut libc::mbstate_t,
    ) -> usize;
    fn wcwidth(wc: libc::wchar_t) -> libc::c_int;
    fn iswcntrl(wc: u32) -> libc::c_int;
}

// ------------------------------------------------------------------
// Locale detection (gnulib gettext_quote / MB_CUR_MAX)
// ------------------------------------------------------------------

/// Whether the locale codeset is UTF-8 (single-byte locales get ''
/// quotes and per-byte isprint checks, like MB_CUR_MAX == 1).
pub fn is_utf8_locale() -> bool {
    static UTF8: OnceLock<bool> = OnceLock::new();
    *UTF8.get_or_init(|| {
        // SAFETY: one-time locale probe at first use.
        unsafe {
            libc::setlocale(libc::LC_ALL, c"".as_ptr());
            let cs = libc::nl_langinfo(libc::CODESET);
            if cs.is_null() {
                return false;
            }
            let v = std::ffi::CStr::from_ptr(cs).to_string_lossy();
            let u = v.to_ascii_uppercase();
            u.contains("UTF-8") || u.contains("UTF8")
        }
    })
}

fn unibyte_locale() -> bool {
    !is_utf8_locale()
}
// ------------------------------------------------------------------
// quotearg: faithful port of quotearg_buffer_restyled for the styles
// pathchk needs (shell_escape+colon, shell_escape_always, locale).
// ------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum QStyle {
    /// Resolved shell_always_quoting_style (all shell styles resolve
    /// to this inside quotearg_buffer_restyled).
    ShellAlways,
    /// c_quoting_style (single-quote restyle).
    CQuote,
    /// locale_quoting_style.
    Locale,
    /// clocale_quoting_style.
    Clocale,
}

struct QState {
    out: Vec<u8>,
    elide: bool,
    style: QStyle,
    escaping: bool,
    pending_shell_escape_end: bool,
    encountered_single_quote: bool,
    all_compat: bool,
    unibyte: bool,
    qtt_colon: bool,
}

impl QState {
    #[inline]
    fn store(&mut self, c: u8) {
        self.out.push(c);
    }

    /// START_ESC — Err means C `goto force_outer_quoting_style`.
    fn start_esc(&mut self) -> Result<(), ()> {
        if self.elide {
            return Err(());
        }
        self.escaping = true;
        if self.style == QStyle::ShellAlways && !self.pending_shell_escape_end {
            self.store(b'\'');
            self.store(b'$');
            self.store(b'\'');
            self.pending_shell_escape_end = true;
        }
        self.store(b'\\');
        Ok(())
    }

    /// END_ESC — runs before every store_c.
    fn end_esc(&mut self) {
        if self.pending_shell_escape_end && !self.escaping {
            self.store(b'\'');
            self.store(b'\'');
            self.pending_shell_escape_end = false;
        }
    }
}

/// UTF-8 quote marks for locale/clocale_quoting_style
/// (gettext_quote fallback).
fn locale_quotes(style: QStyle) -> (&'static [u8], &'static [u8]) {
    if is_utf8_locale() {
        ("\u{2018}".as_bytes(), "\u{2019}".as_bytes())
    } else if style == QStyle::Clocale {
        (b"`", b"'")
    } else {
        (b"'", b"'")
    }
}

/// scan one char / multibyte sequence: (length, printable)
fn scan_mb(arg: &[u8], i: usize, unibyte: bool) -> (usize, bool) {
    if unibyte {
        let c = arg[i];
        return (1, (0x20..=0x7e).contains(&c));
    }
    let rest = &arg[i..];
    match std::str::from_utf8(rest) {
        Ok(s) => {
            let ch = s.chars().next().unwrap();
            (ch.len_utf8(), is_c32print(ch))
        }
        Err(e) => {
            let v = e.valid_up_to();
            if v > 0 {
                let ch = std::str::from_utf8(&rest[..v])
                    .unwrap()
                    .chars()
                    .next()
                    .unwrap();
                (ch.len_utf8(), is_c32print(ch))
            } else {
                (1, false)
            }
        }
    }
}

extern "C" {
    /// POSIX iswprint(3); wint_t is u32 on Linux.
    fn iswprint(wc: u32) -> i32;
}

/// gnulib c32isprint on glibc/Linux resolves to the system iswprint(3)
/// under the (already set) locale.
fn is_c32print(ch: char) -> bool {
    // SAFETY: iswprint is always safe to call; the locale was set by
    // is_utf8_locale() before any multibyte scan.
    unsafe { iswprint(ch as u32) != 0 }
}

/// Result of one quotearg_buffer_restyled pass: output bytes plus the
/// state variables that persist across C's `goto process_input`
/// re-run (pending_shell_escape_end, encountered_single_quote,
/// all_c_and_shell_quote_compat are declared before the label in
/// coreutils 9.4's quotearg.c and therefore carry over).
#[derive(Default)]
pub struct QResult {
    out: Vec<u8>,
    pending_end: bool,
    all_compat: bool,
    encountered_sq: bool,
}

/// One pass of quotearg_buffer_restyled.
/// `pending0` seeds pending_shell_escape_end (nonzero only on the
/// C-faithful re-run after the single-quote scan pass).
/// Err(()) == C `goto force_outer_quoting_style`.
fn quotearg_pass(
    arg: &[u8],
    elide: bool,
    style: QStyle,
    qtt_colon: bool,
    pending0: bool,
) -> Result<QResult, ()> {
    let n = arg.len();
    let (left_quote, right_quote) = if style == QStyle::Locale || style == QStyle::Clocale {
        locale_quotes(style)
    } else {
        (&b"'"[..], &b"'"[..])
    };
    // quote_string: c/shell styles use "'" (shell) or "\"" (c);
    // locale uses right_quote.
    let quote_string: &[u8] = match style {
        QStyle::CQuote => b"\"",
        QStyle::Locale | QStyle::Clocale => right_quote,
        _ => b"'",
    };
    // is_shell: C `quoting_style == shell_always_quoting_style` after
    // style resolution — true for both ShellAlways and CQuote? No:
    // CQuote is the literal c_quoting_style, not shell_always.
    let is_shell = style == QStyle::ShellAlways;

    let mut q = QState {
        out: Vec::new(),
        elide,
        style,
        escaping: false,
        pending_shell_escape_end: pending0,
        encountered_single_quote: false,
        all_compat: true,
        unibyte: unibyte_locale(),
        qtt_colon,
    };

    // ---- style-resolution switch ----
    match style {
        QStyle::CQuote => {
            if !elide {
                q.store(b'"');
            }
        }
        QStyle::Locale | QStyle::Clocale => {
            if !elide {
                for &b in left_quote {
                    q.store(b);
                }
            }
        }
        QStyle::ShellAlways => {
            if !elide {
                q.store(b'\'');
            }
        }
    }

    let mut i = 0usize;
    while i < n {
        q.escaping = false;
        let mut is_right_quote = false;
        // backslash_escapes && style != shell_always && quote_string_len
        // && memeq(arg+i, quote_string)
        if style != QStyle::ShellAlways
            && !quote_string.is_empty()
            && arg[i..].starts_with(quote_string)
        {
            if elide {
                return Err(());
            }
            is_right_quote = true;
        }

        let c = arg[i];
        let mut compat = false;
        let mut esc: Option<u8> = None;
        let mut mb: Option<(usize, bool)> = None;
        let mut pre: Option<&'static [u8]> = None;

        match c {
            0 => {
                q.start_esc()?;
                if style != QStyle::ShellAlways && i + 1 < n && arg[i + 1].is_ascii_digit() {
                    q.store(b'0');
                    q.store(b'0');
                }
                // c = '0' → store_c stores '0' after the escape prefix
                q.end_esc();
                q.store(b'0');
                if !compat {
                    q.all_compat = false;
                }
                i += 1;
                continue;
            }
            b'?' => {
                // trigraph split only for c_quoting_style with
                // QA_SPLIT_TRIGRAPHS — never set for our callers.
                if is_shell && elide {
                    return Err(());
                }
            }
            0x07 => esc = Some(b'a'),
            0x08 => esc = Some(b'b'),
            0x0c => esc = Some(b'f'),
            b'\n' => {
                if is_shell && elide {
                    return Err(());
                }
                esc = Some(b'n');
            }
            b'\r' => {
                if is_shell && elide {
                    return Err(());
                }
                esc = Some(b'r');
            }
            b'\t' => {
                if is_shell && elide {
                    return Err(());
                }
                esc = Some(b't');
            }
            0x0b => esc = Some(b'v'),
            b'\\' => {
                if is_shell {
                    if elide {
                        return Err(());
                    }
                    // goto store_c: raw backslash
                } else {
                    esc = Some(b'\\');
                }
            }
            b'{' | b'}' => {
                if n == 1 {
                    // isolated → falls into #/~ group → i==0 →
                    // space/special group
                    compat = true;
                    if is_shell && elide {
                        return Err(());
                    }
                }
            }
            b'#' | b'~' => {
                if i == 0 {
                    compat = true;
                    if is_shell && elide {
                        return Err(());
                    }
                }
            }
            b' ' => {
                compat = true;
                if is_shell && elide {
                    return Err(());
                }
            }
            b'!' | b'"' | b'$' | b'&' | b'(' | b')' | b'*' | b';' | b'<' | b'=' | b'>' | b'['
            | b'^' | b'`' | b'|' => {
                if is_shell && elide {
                    return Err(());
                }
            }
            b'\'' => {
                q.encountered_single_quote = true;
                compat = true;
                if is_shell {
                    if elide {
                        return Err(());
                    }
                    pre = Some(b"'\\'");
                    q.pending_shell_escape_end = false;
                }
            }
            b'%'
            | b'+'
            | b','
            | b'-'
            | b'.'
            | b'/'
            | b'0'..=b'9'
            | b'A'..=b'Z'
            | b']'
            | b'_'
            | b'a'..=b'z'
            | b':' => {
                compat = true;
            }
            _ => {
                mb = Some(scan_mb(arg, i, q.unibyte));
            }
        }

        if let Some((m, printable)) = mb {
            compat = printable;
            if 1 < m || (!printable) {
                // multibyte sequence or unprintable unibyte char
                let ilim = i + m;
                let mut j = i;
                let mut cc = arg[j];
                loop {
                    if !printable {
                        q.start_esc()?;
                        q.store(b'0' + (cc >> 6));
                        q.store(b'0' + ((cc >> 3) & 7));
                        cc = b'0' + (cc & 7);
                    } else if is_right_quote {
                        q.store(b'\\');
                        is_right_quote = false;
                    }
                    if ilim <= j + 1 {
                        break;
                    }
                    q.end_esc();
                    q.store(cc);
                    j += 1;
                    cc = arg[j];
                }
                q.end_esc();
                q.store(cc);
                if !compat {
                    q.all_compat = false;
                }
                i = j + 1;
                continue;
            }
        }

        // quote_these_too escape: consulted when
        // ((backslash_escapes && style != shell_always) || elide)
        // && quote_these_too && bit(c).  backslash_escapes and
        // quote_string_len are always true for our styles; only ':'
        // is ever flagged.
        if !is_right_quote && (!is_shell || elide) && q.qtt_colon && c == b':' {
            q.start_esc()?;
            q.end_esc();
            q.store(b':');
            if !compat {
                q.all_compat = false;
            }
            i += 1;
            continue;
        }

        if let Some(p) = pre {
            for &b in p {
                q.store(b);
            }
        }
        if esc.is_some() {
            q.start_esc()?;
        }
        q.end_esc();
        q.store(esc.unwrap_or(c));
        if !compat {
            q.all_compat = false;
        }
        i += 1;
    }

    if q.out.is_empty() && is_shell && elide {
        return Err(());
    }

    // closing quote_string
    if !elide {
        for &b in quote_string {
            q.store(b);
        }
    }
    Ok(QResult {
        out: q.out,
        pending_end: q.pending_shell_escape_end,
        all_compat: q.all_compat,
        encountered_sq: q.encountered_single_quote,
    })
}

/// Non-elide shell_always pass with the C-faithful single-quote
/// handling: a scan pass detects whether every character is compatible
/// with both C and shell quoting; if so the result is restyled to
/// c_quoting_style, otherwise the pass re-runs with
/// pending_shell_escape_end carried over from the scan.
fn quotearg_shell_full(arg: &[u8], qtt_colon: bool) -> Vec<u8> {
    let r = quotearg_pass(arg, false, QStyle::ShellAlways, qtt_colon, false).unwrap_or_default();
    if !r.encountered_sq {
        return r.out;
    }
    if r.all_compat {
        return quotearg_pass(arg, false, QStyle::CQuote, qtt_colon, false)
            .map(|x| x.out)
            .unwrap_or_default();
    }
    quotearg_pass(arg, false, QStyle::ShellAlways, qtt_colon, r.pending_end)
        .map(|x| x.out)
        .unwrap_or_default()
}

/// quotef(): shell-escape quoting with ':' in quote_these_too.
/// Used for file-name diagnostics (coreutils quotef).
pub fn quotef(name: &[u8]) -> Vec<u8> {
    match quotearg_pass(name, true, QStyle::ShellAlways, true, false) {
        Ok(v) => v.out,
        Err(()) => quotearg_shell_full(name, false),
    }
}

/// quoteaf(): shell_escape_always_quoting_style — always '…' quoted,
/// restyled to "…" when a single quote is the only problem.
pub fn quoteaf(name: &[u8]) -> Vec<u8> {
    quotearg_shell_full(name, false)
}

/// quote(): locale_quoting_style — always quoted, C-style escapes.
pub fn quote_locale(name: &[u8]) -> Vec<u8> {
    quotearg_pass(name, false, QStyle::Locale, false, false)
        .map(|x| x.out)
        .unwrap_or_default()
}
/// Mirrors gnulib `emit_ancillary_info`: returns true when the
/// effective LC_MESSAGES locale name starts with "en_" (English
/// locales suppress the --help translation-bugs line). Applies
/// `setlocale(LC_ALL, "")` first, like `initialize_main`.
pub fn lc_messages_is_en() -> bool {
    // SAFETY: setlocale with valid category and ""/NULL pointers is
    // always safe; the returned pointer is a static C string.
    unsafe {
        libc::setlocale(libc::LC_ALL, c"".as_ptr());
        let p = libc::setlocale(libc::LC_MESSAGES, std::ptr::null());
        if p.is_null() {
            return false;
        }
        std::ffi::CStr::from_ptr(p).to_bytes().starts_with(b"en_")
    }
}

use std::ffi::CStr;
#[cfg(unix)]
#[allow(dead_code)]
fn errno() -> i32 {
    // SAFETY: __errno_location is always available on Linux/glibc.
    unsafe { *libc::__errno_location() }
}

/// strerror(3) text for `errno`, matching error(3) output.
pub fn errno_str(e: i32) -> Vec<u8> {
    // SAFETY: strerror returns a pointer to a static C string.
    unsafe {
        let p = libc::strerror(e);
        if p.is_null() {
            Vec::new()
        } else {
            CStr::from_ptr(p).to_bytes().to_vec()
        }
    }
}
fn stderr_write(b: &[u8]) {
    flush_stdout();
    // SAFETY: write stderr.
    unsafe {
        libc::write(libc::STDERR_FILENO, b.as_ptr() as *const _, b.len());
    }
}

thread_local! {
    static OUT_BUF: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn out_write_all(b: &[u8]) {
    // SAFETY: write stdout.
    unsafe {
        let mut off = 0usize;
        while off < b.len() {
            let n = libc::write(
                libc::STDOUT_FILENO,
                b[off..].as_ptr() as *const _,
                b.len() - off,
            );
            if n <= 0 {
                break;
            }
            off += n as usize;
        }
    }
}

fn flush_stdout() {
    let head: Vec<u8> = OUT_BUF.with(|o| std::mem::take(&mut *o.borrow_mut()));
    if !head.is_empty() {
        out_write_all(&head);
    }
}

/// exit(3) equivalent: flush stdio stdout first (atexit close_stdout).
fn xexit(code: i32) -> ! {
    flush_stdout();
    std::process::exit(code);
}

const GETOPT_HELP_CHAR: i32 = -2;
const GETOPT_VERSION_CHAR: i32 = -3;

struct LongOpt {
    name: &'static [u8],
    has_arg: u8, // 0 none, 1 required
    val: i32,
}

/// One getopt result for kill's dispatch.
struct GOut {
    c: i32,
    /// attached/next-element argument bytes (required-arg opts, and
    /// optional-arg letters when rest-of-element exists)
    optarg: Option<Vec<u8>>,
    /// getopt_long option index for long opts (-1 for short opts)
    oi: i32,
}

enum GStep {
    Opt(GOut),
    Done,
}

/// Faithful port of glibc getopt state. `perm[k]` is the args index
/// sitting at argv position k+1 (argv[0]=prog is implicit).
struct GOpt {
    perm: Vec<usize>,
    argc: usize, // args.len() + 1
    optind: usize,
    first_nonopt: usize,
    last_nonopt: usize,
    /// (perm index, byte pos) of next unconsumed option char
    nextchar: Option<(usize, usize)>,
    /// 0=PERMUTE, 1=REQUIRE_ORDER, 2=RETURN_IN_ORDER (gnulib ordering)
    ordering: u8,
    longopts: &'static [LongOpt],
    optstring: &'static [u8],
}

impl GOpt {
    fn new(
        args: &[Vec<u8>],
        posix: bool,
        longopts: &'static [LongOpt],
        optstring: &'static [u8],
    ) -> Self {
        // gnulib getopt_init: optstring[0] '-'/'+' overrides POSIXLY_CORRECT.
        let ordering = match optstring.first() {
            Some(b'-') => 2,
            Some(b'+') => 1,
            _ if posix => 1,
            _ => 0,
        };
        GOpt {
            perm: (0..args.len()).collect(),
            argc: args.len() + 1,
            optind: 1,
            first_nonopt: 1,
            last_nonopt: 1,
            nextchar: None,
            ordering,
            longopts,
            optstring,
        }
    }

    /// glibc optstring class for short option `c`:
    /// 0=invalid, 1=optional arg (::), 2=no arg, 3=required arg (:)
    fn optclass(&self, c: u8) -> u8 {
        let s = self.optstring;
        let mut i = 0;
        // skip leading '+'/'-' ordering chars
        while i < s.len() && (s[i] == b'+' || s[i] == b'-') {
            i += 1;
        }
        while i < s.len() {
            if s[i] == c {
                if i + 1 < s.len() && s[i + 1] == b':' {
                    if i + 2 < s.len() && s[i + 2] == b':' {
                        return 1;
                    }
                    return 3;
                }
                return 2;
            }
            i += 1;
        }
        0
    }

    fn elem<'a>(&self, args: &'a [Vec<u8>], argv_idx: usize) -> &'a [u8] {
        &args[self.perm[argv_idx - 1]]
    }

    /// NONOPTION_P: doesn't start with '-' or is exactly "-".
    fn nonoption_p(&self, args: &[Vec<u8>], argv_idx: usize) -> bool {
        let e = self.elem(args, argv_idx);
        e.first() != Some(&b'-') || e.len() == 1
    }

    /// exchange(): swap nonopt block [first_nonopt,last_nonopt) with
    /// processed-option block [last_nonopt,optind), all argv indices.
    fn exchange(&mut self) {
        let (mut bottom, middle, mut top) =
            (self.first_nonopt - 1, self.last_nonopt - 1, self.optind - 1);
        while top > middle && middle > bottom {
            if top - middle > middle - bottom {
                let len = middle - bottom;
                for i in 0..len {
                    self.perm.swap(bottom + i, top - (middle - bottom) + i);
                }
                top -= len;
            } else {
                let len = top - middle;
                for i in 0..len {
                    self.perm.swap(bottom + i, middle + i);
                }
                bottom += len;
            }
        }
        self.first_nonopt += self.optind - self.last_nonopt;
        self.last_nonopt = self.optind;
    }

    /// The advance-to-next-element block of _getopt_internal_r.
    /// Returns: Some(step) when an option result/error/done is ready,
    /// None when nextchar was set for short-option processing.
    fn advance(&mut self, args: &[Vec<u8>], argv0: &[u8]) -> Result<Option<GStep>, ()> {
        if self.last_nonopt > self.optind {
            self.last_nonopt = self.optind;
        }
        if self.first_nonopt > self.optind {
            self.first_nonopt = self.optind;
        }

        if self.ordering == 0 {
            // PERMUTE
            if self.first_nonopt != self.last_nonopt && self.last_nonopt != self.optind {
                self.exchange();
            } else if self.last_nonopt != self.optind {
                self.first_nonopt = self.optind;
            }
            while self.optind < self.argc && self.nonoption_p(args, self.optind) {
                self.optind += 1;
            }
            self.last_nonopt = self.optind;
        }

        // "--" ends options: skip it, exchange with previous
        // non-options as if it were an option, skip the rest (all
        // orderings — glibc does this unconditionally).
        if self.optind != self.argc && self.elem(args, self.optind) == b"--" {
            self.optind += 1;
            if self.first_nonopt != self.last_nonopt && self.last_nonopt != self.optind {
                self.exchange();
            } else if self.first_nonopt == self.last_nonopt {
                self.first_nonopt = self.optind;
            }
            self.last_nonopt = self.argc;
            self.optind = self.argc;
        }

        if self.optind == self.argc {
            if self.first_nonopt != self.last_nonopt {
                self.optind = self.first_nonopt;
            }
            return Ok(Some(GStep::Done));
        }

        if self.nonoption_p(args, self.optind) {
            match self.ordering {
                1 => return Ok(Some(GStep::Done)),
                2 => {
                    // RETURN_IN_ORDER: pass the non-option through as
                    // option char 1 with optarg = the element itself.
                    let e = self.elem(args, self.optind).to_vec();
                    self.optind += 1;
                    return Ok(Some(GStep::Opt(GOut {
                        c: 1,
                        optarg: Some(e),
                        oi: -1,
                    })));
                }
                _ => return Err(()),
            }
        }

        // option element found
        let e = self.elem(args, self.optind);
        if e.len() > 1 && e[1] == b'-' {
            // "--foo" is always a long option ("--" handled above)
            self.nextchar = Some((self.optind - 1, 2));
            return self.process_long(args, argv0).map(Some);
        }
        // short option cluster
        self.nextchar = Some((self.optind - 1, 1));
        Ok(None)
    }

    /// process_long_option: nextchar points at name start (after "--").
    fn process_long(&mut self, args: &[Vec<u8>], argv0: &[u8]) -> Result<GStep, ()> {
        let (pidx, cpos) = self.nextchar.take().unwrap();
        let aidx = self.perm[pidx];
        let elem = args[aidx].clone();
        // nameend: scan from cpos until '=' or end
        let mut nameend = cpos;
        while nameend < elem.len() && elem[nameend] != b'=' {
            nameend += 1;
        }
        let name = &elem[cpos..nameend];
        let namelen = name.len();
        let rest = &elem[cpos..]; // nextchar to NUL for messages

        // exact match
        let mut pfound: Option<&LongOpt> = None;
        for p in self.longopts {
            if p.name.len() == namelen && p.name[..namelen] == *name {
                pfound = Some(p);
                break;
            }
        }

        if pfound.is_none() {
            // abbreviations: first nonexact match + differing later ones
            let mut ambig_set = 0u32;
            let mut any_diff = false;
            let mut f: Option<&LongOpt> = None;
            for (idx, p) in self.longopts.iter().enumerate() {
                if p.name.len() >= namelen && p.name[..namelen] == *name {
                    match f {
                        None => {
                            f = Some(p);
                            ambig_set |= 1 << idx;
                        }
                        Some(first) if p.has_arg != first.has_arg || p.val != first.val => {
                            ambig_set |= 1 << idx;
                            any_diff = true;
                        }
                        _ => {}
                    }
                }
            }
            if any_diff {
                let mut msg = argv0.to_vec();
                msg.extend_from_slice(b": option '--");
                msg.extend_from_slice(rest);
                msg.extend_from_slice(b"' is ambiguous; possibilities:");
                for (idx, p) in self.longopts.iter().enumerate() {
                    if ambig_set & (1 << idx) != 0 {
                        msg.extend_from_slice(b" '--");
                        msg.extend_from_slice(p.name);
                        msg.push(b'\'');
                    }
                }
                msg.push(b'\n');
                stderr_write(&msg);
                self.optind += 1;
                return Ok(GStep::Opt(GOut {
                    c: b'?' as i32,
                    optarg: None,
                    oi: -1,
                }));
            }
            pfound = f;
        }

        let p = match pfound {
            Some(p) => p,
            None => {
                let mut msg = argv0.to_vec();
                msg.extend_from_slice(b": unrecognized option '--");
                msg.extend_from_slice(rest);
                msg.push(b'\'');
                msg.push(b'\n');
                stderr_write(&msg);
                self.optind += 1;
                return Ok(GStep::Opt(GOut {
                    c: b'?' as i32,
                    optarg: None,
                    oi: -1,
                }));
            }
        };

        // matched: consume element
        self.optind += 1;

        let optarg: Option<Vec<u8>>;
        if nameend < elem.len() {
            // '=' present
            if p.has_arg == 1 || p.has_arg == 2 {
                optarg = Some(elem[nameend + 1..].to_vec());
            } else {
                let mut m = argv0.to_vec();
                m.extend_from_slice(b": option '--");
                m.extend_from_slice(p.name);
                m.extend_from_slice(b"' doesn't allow an argument\n");
                stderr_write(&m);
                return Ok(GStep::Opt(GOut {
                    c: b'?' as i32,
                    optarg: None,
                    oi: -1,
                }));
            }
        } else if p.has_arg == 2 {
            // optional_argument: no '=' → no optarg, don't consume next
            optarg = None;
        } else if p.has_arg == 1 {
            if self.optind < self.argc {
                let naidx = self.perm[self.optind - 1];
                optarg = Some(args[naidx].clone());
                self.optind += 1;
            } else {
                let mut m = argv0.to_vec();
                m.extend_from_slice(b": option '--");
                m.extend_from_slice(p.name);
                m.extend_from_slice(b"' requires an argument\n");
                stderr_write(&m);
                return Ok(GStep::Opt(GOut {
                    c: b'?' as i32,
                    optarg: None,
                    oi: -1,
                }));
            }
        } else {
            optarg = None;
        }

        let oi = self
            .longopts
            .iter()
            .position(|q| std::ptr::eq(q, p))
            .map(|i| i as i32)
            .unwrap_or(-1);
        Ok(GStep::Opt(GOut {
            c: p.val,
            optarg,
            oi,
        }))
    }

    /// One _getopt_internal_r step for short options.
    /// nextchar must be set (by advance).
    fn next_short(&mut self, args: &[Vec<u8>], argv0: &[u8]) -> Result<GStep, ()> {
        let (pidx, mut cpos) = self.nextchar.take().unwrap();
        let aidx = self.perm[pidx];
        let elem = args[aidx].clone();
        let c = elem[cpos];
        cpos += 1;
        self.nextchar = if cpos < elem.len() {
            Some((pidx, cpos))
        } else {
            None
        };
        // "Increment optind when we start to process its last character."
        if cpos >= elem.len() {
            self.optind += 1;
        }

        let cls = self.optclass(c);
        if cls == 0 {
            let mut msg = argv0.to_vec();
            msg.extend_from_slice(b": invalid option -- '");
            msg.push(c);
            msg.push(b'\'');
            msg.push(b'\n');
            stderr_write(&msg);
            return Ok(GStep::Opt(GOut {
                c: b'?' as i32,
                optarg: None,
                oi: -1,
            }));
        }

        match cls {
            1 => {
                // optional arg (::)
                let optarg = if cpos < elem.len() {
                    // rest of element is the arg; element consumed
                    self.optind += 1;
                    self.nextchar = None;
                    Some(elem[cpos..].to_vec())
                } else {
                    None
                };
                Ok(GStep::Opt(GOut {
                    c: c as i32,
                    optarg,
                    oi: -1,
                }))
            }
            2 => Ok(GStep::Opt(GOut {
                c: c as i32,
                optarg: None,
                oi: -1,
            })),
            _ => {
                // required arg (:)
                let optarg = if cpos < elem.len() {
                    self.optind += 1;
                    self.nextchar = None;
                    elem[cpos..].to_vec()
                } else if self.optind < self.argc {
                    let naidx = self.perm[self.optind - 1];
                    let v = args[naidx].clone();
                    self.optind += 1;
                    v
                } else {
                    let mut msg = argv0.to_vec();
                    msg.extend_from_slice(b": option requires an argument -- '");
                    msg.push(c);
                    msg.push(b'\'');
                    msg.push(b'\n');
                    stderr_write(&msg);
                    return Ok(GStep::Opt(GOut {
                        c: b'?' as i32,
                        optarg: None,
                        oi: -1,
                    }));
                };
                Ok(GStep::Opt(GOut {
                    c: c as i32,
                    optarg: Some(optarg),
                    oi: -1,
                }))
            }
        }
    }

    /// Remaining operands: argv[optind..argc] in permuted order
    /// (optind was reset to first_nonopt by the Done path when
    /// permutation moved non-options to the front).
    fn operands<'a>(&self, args: &'a [Vec<u8>]) -> Vec<&'a [u8]> {
        (self.optind..self.argc)
            .map(|i| self.elem(args, i))
            .collect()
    }

    /// One full getopt step.
    fn step(&mut self, args: &[Vec<u8>], argv0: &[u8]) -> Result<GStep, ()> {
        if self.nextchar.is_none() {
            if let Some(s) = self.advance(args, argv0)? {
                return Ok(s);
            }
            // nextchar now set → fall through to next_short
        }
        self.next_short(args, argv0)
    }
}
const LOK: u8 = 0;
const LOVER: u8 = 1; // LONGINT_OVERFLOW
const LSFX: u8 = 2; // LONGINT_INVALID_SUFFIX_CHAR
const LINV: u8 = 4; // LONGINT_INVALID

// gnulib xstrtol base-10 (signed), valid_suffixes semantics:
// '0' entry enables iB/kB-style second suffixes for power letters.
// Returns (value clamped to i64, err bits).
// Suffix processing for tail s[pos..] with parsed value tmp.
// bkm_scale: multiply with i64-range overflow → saturate + flag.

fn clamp_i64(v: i128) -> i64 {
    if v > i64::MAX as i128 {
        i64::MAX
    } else if v < i64::MIN as i128 {
        i64::MIN
    } else {
        v as i64
    }
}

// ==================================================================
// xstrtol unsigned/signed variants returning endptr (for humblock and
// du's -d/-t/-B argument parsing).
// ==================================================================

/// strtoumax base-10 prefix: returns (value, digits_end_pos).
fn strtoumax_prefix(s: &[u8]) -> (u128, usize, u8) {
    let mut i = 0;
    while i < s.len() && s[i].is_ascii_whitespace() {
        i += 1;
    }
    if i < s.len() && (s[i] == b'+' || s[i] == b'-') {
        i += 1;
    }
    let mut v: u128 = 0;
    let mut of = false;
    while i < s.len() && s[i].is_ascii_digit() {
        v = v.saturating_mul(10).saturating_add((s[i] - b'0') as u128);
        if v > u64::MAX as u128 {
            of = true;
        }
        i += 1;
    }
    (v, i, if of { LOVER } else { LOK })
}

/// xstrtoumax: (value, err, endpos). valid_suffixes "...0" enables
/// iB/kB/D second-suffix forms.
fn xstrtoumax_ptr(s: &[u8], valid: &[u8]) -> (u64, u8, usize) {
    // __xstrtol unsigned path: '-' after whitespace → LONGINT_INVALID
    // with endptr = nptr (start).
    {
        let mut i = 0;
        while i < s.len() && s[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < s.len() && s[i] == b'-' {
            return (0, LINV, 0);
        }
    }
    let (mut v, pos, mut err) = strtoumax_prefix(s);
    if pos == 0 || (pos == s.len() && s[pos - 1].is_ascii_whitespace()) {
        // no conversion
    }
    // ndig==0 case: check first char (of s incl. ws/sign skip? C uses
    // *p==s → endptr at start; but suffix check uses s[0]? gnulib:
    // if (*p == s) { if valid_suffix contains *s → tmp=1, p=s } — uses
    // first char of ORIGINAL s.
    let first = s.first().copied().unwrap_or(0);
    let had_digits = {
        // recompute: digits were consumed iff pos>0 and the char before
        // pos region contained a digit — simpler: rescan
        let mut i = 0;
        while i < s.len() && s[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < s.len() && (s[i] == b'+' || s[i] == b'-') {
            i += 1;
        }
        i < s.len() && s[i].is_ascii_digit()
    };
    if !had_digits {
        if first != 0 && valid.contains(&first) {
            // number = 1, suffix at pos 0
            return xstrtoumax_suffix(valid, s, 0, 1, LOK);
        }
        return (0, LINV, 0);
    }
    if v > u64::MAX as u128 {
        err |= LOVER;
        v = u64::MAX as u128;
    }
    xstrtoumax_suffix(valid, s, pos, v as u64, err)
}

fn xstrtoumax_suffix(
    valid: &[u8],
    s: &[u8],
    pos: usize,
    mut tmp: u64,
    mut err: u8,
) -> (u64, u8, usize) {
    if pos >= s.len() {
        return (tmp, err, pos);
    }
    let c = s[pos];
    if !valid.contains(&c) {
        return (tmp, err | LSFX, pos);
    }
    let mut base: u128 = 1024;
    let mut suffixes = 1usize;
    let powish = matches!(
        c,
        b'E' | b'G'
            | b'g'
            | b'k'
            | b'K'
            | b'M'
            | b'm'
            | b'P'
            | b'Q'
            | b'R'
            | b'T'
            | b't'
            | b'Y'
            | b'Z'
    );
    if powish && valid.contains(&b'0') && pos + 1 < s.len() {
        match s[pos + 1] {
            b'i' => {
                if pos + 2 < s.len() && s[pos + 2] == b'B' {
                    suffixes += 2;
                }
            }
            b'B' | b'D' => {
                base = 1000;
                suffixes += 1;
            }
            _ => {}
        }
    }
    let (mul, is_pow, pexp) = match c {
        b'b' => (512u128, false, 0u32),
        b'B' => (1024, false, 0),
        b'c' => (1, false, 0),
        b'w' => (2, false, 0),
        b'E' => (0, true, 6),
        b'G' | b'g' => (0, true, 3),
        b'k' | b'K' => (0, true, 1),
        b'M' | b'm' => (0, true, 2),
        b'P' => (0, true, 5),
        b'Q' => (0, true, 10),
        b'R' => (0, true, 9),
        b'T' | b't' => (0, true, 4),
        b'Y' => (0, true, 8),
        b'Z' => (0, true, 7),
        _ => return (tmp, err | LSFX, pos),
    };
    let mut m: u128 = if is_pow {
        let mut r: u128 = 1;
        for _ in 0..pexp {
            r = r.saturating_mul(base);
        }
        r
    } else {
        mul
    };
    let _ = &mut m;
    // overflow-checked multiply like bkm_scale (unsigned → u64 max)
    let prod = (tmp as u128).saturating_mul(if is_pow {
        let mut r: u128 = 1;
        for _ in 0..pexp {
            r = r.saturating_mul(base);
        }
        r
    } else {
        mul
    });
    if prod > u64::MAX as u128 {
        err |= LOVER;
        tmp = u64::MAX;
    } else {
        tmp = prod as u64;
    }
    let next = pos + suffixes;
    if next < s.len() {
        err |= LSFX;
    }
    (tmp, err, next)
}
// ==================================================================
// nstrftime/fprintftime — subset port covering du's needs
// ==================================================================

struct Tm {
    sec: i64,
    nsec: i64,
    tm: libc::tm,
}

fn local_tm(sec: i64) -> Option<libc::tm> {
    unsafe {
        let t = sec as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() {
            None
        } else {
            Some(tm)
        }
    }
}

// nl_langinfo for month/weekday names (LC_TIME).
fn langinfo(item: libc::c_int) -> Vec<u8> {
    unsafe {
        let p = libc::nl_langinfo(item);
        if p.is_null() {
            return Vec::new();
        }
        std::ffi::CStr::from_ptr(p).to_bytes().to_vec()
    }
}

type TmNames = (Vec<Vec<u8>>, Vec<Vec<u8>>, Vec<Vec<u8>>, Vec<Vec<u8>>);

fn tm_names() -> TmNames {
    // returns (abday, day, abmon, mon)
    let mut abday = Vec::new();
    let mut day = Vec::new();
    let mut abmon = Vec::new();
    let mut mon = Vec::new();
    for i in 0..7 {
        abday.push(langinfo(libc::ABDAY_1 + i));
        day.push(langinfo(libc::DAY_1 + i));
    }
    for i in 0..12 {
        abmon.push(langinfo(libc::ABMON_1 + i));
        mon.push(langinfo(libc::MON_1 + i));
    }
    (abday, day, abmon, mon)
}

fn apply_case(s: &mut [u8], low: bool, up: bool) {
    if low {
        for c in s.iter_mut() {
            *c = c.to_ascii_lowercase();
        }
    } else if up {
        for c in s.iter_mut() {
            *c = c.to_ascii_uppercase();
        }
    }
}

/// width_add/width_cpy: prepend `width - len` fill chars ('0'/'+' pad →
/// '0', anything else → ' '); pad '-' or width < 0 → no padding.
fn pad_width(s: Vec<u8>, pad: u8, width: i32) -> Vec<u8> {
    if pad == b'-' || width < 0 {
        return s;
    }
    let w = width as usize;
    if s.len() >= w {
        return s;
    }
    let fill = if pad == b'0' || pad == b'+' {
        b'0'
    } else {
        b' '
    };
    let mut out = Vec::with_capacity(w);
    out.resize(w - s.len(), fill);
    out.extend_from_slice(&s);
    out
}

/// DO_NUMBER / DO_SIGNED_NUMBER semantics: digits zero-padded to `digits`,
/// then width-padded with `pad` ('0' default for numbers).
fn num_str(v: i64, digits: usize, pad: u8, width: i32) -> Vec<u8> {
    let neg = v < 0;
    let mag = v.unsigned_abs();
    let mut s = mag.to_string().into_bytes();
    while s.len() < digits {
        s.insert(0, b'0');
    }
    if neg {
        s.insert(0, b'-');
    }
    pad_width(s, pad, width)
}

/// fprintftime: format `when` (sec+nsec) per `format` into out.
/// `tz` is the local timezone (already applied via localtime).
pub(crate) fn fprintftime(format: &[u8], when: &Tm, out: &mut Vec<u8>) {
    fprintftime_up(format, when, out, false)
}

fn fprintftime_up(format: &[u8], when: &Tm, out: &mut Vec<u8>, upcase: bool) {
    let tm = &when.tm;
    let (abday, day, abmon, mon) = tm_names();
    let year: i64 = tm.tm_year as i64 + 1900;
    let isoywd = iso_week_date(year, (tm.tm_yday + 1) as i64, tm.tm_wday as i64);
    // nstrftime keeps to_uppcase/to_lowcase function-scope: '^' sets
    // to_uppcase permanently; %P forces to_lowcase; per-directive '#'
    // mutates them for that directive's output.
    let mut to_uppcase = upcase;
    let mut to_lowcase = false;
    let mut i = 0;
    while i < format.len() {
        let c = format[i];
        if c != b'%' {
            out.push(c);
            i += 1;
            continue;
        }
        let start = i;
        i += 1;
        if i >= format.len() {
            // trailing '%' → literal
            out.push(b'%');
            break;
        }
        // flags — nstrftime: '_','-','+','0' are pad chars; '^' sets
        // to_uppcase; '#' is per-directive change_case.
        let mut pad: Option<u8> = None;
        let mut change_case = false;
        loop {
            if i >= format.len() {
                break;
            }
            match format[i] {
                b'_' => pad = Some(b' '),
                b'-' => pad = Some(b'-'),
                b'+' => pad = Some(b'+'),
                b'0' => pad = Some(b'0'),
                b'^' => to_uppcase = true,
                b'#' => change_case = true,
                _ => break,
            }
            i += 1;
        }
        // width
        let mut width: i32 = -1;
        while i < format.len() && format[i].is_ascii_digit() {
            width = if width < 0 { 0 } else { width };
            width = width
                .saturating_mul(10)
                .saturating_add((format[i] - b'0') as i32);
            i += 1;
        }
        // modifier E/O
        let mut modifier = 0u8;
        if i < format.len() && (format[i] == b'E' || format[i] == b'O') {
            modifier = format[i];
            i += 1;
        }
        if i >= format.len() {
            // '%' at end after modifiers → literal whole spec
            out.extend_from_slice(&format[start..i]);
            break;
        }
        let conv = format[i];
        i += 1;
        // pad defaults: '0' for numbers, space for text (nstrftime pad==0)
        let p_num = pad.unwrap_or(b'0');
        let p_txt = pad.unwrap_or(b' ');
        let w = if width < 0 { -1 } else { width };
        macro_rules! emit_num {
            ($v:expr, $d:expr) => {{
                let mut s = num_str($v, $d, p_num, w);
                apply_case(&mut s, to_lowcase, to_uppcase);
                out.extend_from_slice(&s);
            }};
        }
        macro_rules! emit_str {
            ($s:expr) => {{
                let mut s = $s;
                apply_case(&mut s, to_lowcase, to_uppcase);
                out.extend_from_slice(&pad_width(s, p_txt, w));
            }};
        }
        macro_rules! emit_lit {
            () => {{
                out.extend_from_slice(&format[start..i]);
            }};
        }
        // bad_format guard for E/O on directives that reject them
        // Precise modifier legality (nstrftime): E allowed only on
        // c,C,x,X,y,Y? and O only on numeric fields. Implement inline:
        let legal = match conv {
            b'c' | b'x' | b'X' | b'y' | b'Y' | b'C' => modifier == 0 || modifier == b'E',
            b'd' | b'e' | b'H' | b'I' | b'j' | b'm' | b'M' | b'S' | b'u' | b'U' | b'V' | b'w'
            | b'W' | b'g' | b'G' => modifier == 0 || modifier == b'O',
            b'Z' | b'z' | b'%' | b'a' | b'A' | b'b' | b'h' | b'B' | b'D' | b'F' | b'k' | b'l'
            | b'n' | b'P' | b'p' | b'q' | b'R' | b'r' | b's' | b'T' | b't' | b'N' | b':' => {
                modifier == 0
            }
            _ => true, // unknown → literal
        };
        if !legal {
            emit_lit!();
            continue;
        }
        match conv {
            b'%' => out.push(b'%'),
            b'a' | b'A' | b'b' | b'h' | b'B' => {
                if change_case {
                    to_uppcase = true;
                    to_lowcase = false;
                }
                let idx = if conv == b'a' || conv == b'A' {
                    tm.tm_wday as usize
                } else {
                    tm.tm_mon as usize
                };
                let s = match conv {
                    b'a' => abday[idx].clone(),
                    b'A' => day[idx].clone(),
                    b'b' | b'h' => abmon[idx].clone(),
                    _ => mon[idx].clone(),
                };
                emit_str!(s);
            }
            b'c' => {
                // %c = D_T_FMT recursive
                let f = langinfo(libc::D_T_FMT);
                if f.is_empty() {
                    emit_lit!();
                } else {
                    fprintftime_up(&f, when, out, to_uppcase);
                }
            }
            b'C' => {
                let tm_year = tm.tm_year as i64;
                let neg_year = tm_year < -1900;
                let zero_1899 = !neg_year && tm_year < 0;
                let century = (tm_year - 99 * i64::from(zero_1899)) / 100 + 19;
                let _ = neg_year;
                emit_num!(century, 2)
            }
            b'x' => {
                let f = langinfo(libc::D_FMT);
                if f.is_empty() {
                    emit_lit!();
                } else {
                    fprintftime_up(&f, when, out, to_uppcase);
                }
            }
            b'X' => {
                let f = langinfo(libc::T_FMT);
                if f.is_empty() {
                    emit_lit!();
                } else {
                    fprintftime_up(&f, when, out, to_uppcase);
                }
            }
            b'D' => {
                // %m/%d/%y subformat
                let sub = format!("{:02}/{:02}/{:02}", tm.tm_mon + 1, tm.tm_mday, year % 100);
                emit_str!(sub.into_bytes());
            }
            b'd' => emit_num!(tm.tm_mday as i64, 2),
            b'e' => {
                // space-padded day
                let s = format!("{:2}", tm.tm_mday);
                emit_str!(s.into_bytes());
            }
            b'F' => {
                let sub = format!("{:04}-{:02}-{:02}", year, tm.tm_mon + 1, tm.tm_mday);
                emit_str!(sub.into_bytes());
            }
            b'H' => emit_num!(tm.tm_hour as i64, 2),
            b'I' => {
                let h = tm.tm_hour % 12;
                emit_num!(if h == 0 { 12 } else { h } as i64, 2)
            }
            b'k' => {
                let s = format!("{:2}", tm.tm_hour);
                emit_str!(s.into_bytes());
            }
            b'l' => {
                let h = tm.tm_hour % 12;
                let h = if h == 0 { 12 } else { h };
                let s = format!("{:2}", h);
                emit_str!(s.into_bytes());
            }
            b'j' => emit_num!((tm.tm_yday + 1) as i64, 3),
            b'M' => emit_num!(tm.tm_min as i64, 2),
            b'm' => emit_num!((tm.tm_mon + 1) as i64, 2),
            b'N' => {
                // GNU extension: nanoseconds with width semantics
                let mut n = when.nsec;
                let ns_digits = 9i32;
                let width = if w < 0 { ns_digits } else { w };
                let mut ndigs = ns_digits;
                let mut nn = n;
                while width < ndigs || (1 < ndigs && nn % 10 == 0) {
                    ndigs -= 1;
                    nn /= 10;
                }
                n = nn;
                let mut s = vec![0u8; ndigs as usize];
                for j in (0..ndigs as usize).rev() {
                    s[j] = b'0' + (n % 10) as u8;
                    n /= 10;
                }
                // width_cpy(0, ndigs, buf) then width_add(width-ndigs):
                // digits first, then (width-ndigs) pad chars appended.
                // pad defaults to '0' for %N.
                let p = p_num;
                let extra = width - ndigs;
                if extra > 0 && p != b'-' {
                    let fill = if p == b'0' || p == b'+' { b'0' } else { b' ' };
                    s.resize(s.len() + extra as usize, fill);
                }
                out.extend_from_slice(&s);
            }
            b'n' => out.push(b'\n'),
            b'P' => {
                // %P forces to_lowcase permanently (nstrftime.c)
                to_lowcase = true;
                let s = if tm.tm_hour < 12 {
                    b"am".to_vec()
                } else {
                    b"pm".to_vec()
                };
                emit_str!(s);
            }
            b'p' => {
                if change_case {
                    to_uppcase = false;
                    to_lowcase = true;
                }
                let s = if tm.tm_hour < 12 {
                    langinfo(libc::AM_STR)
                } else {
                    langinfo(libc::PM_STR)
                };
                emit_str!(s);
            }
            b'q' => emit_num!((((tm.tm_mon as i64) * 11) >> 5) + 1, 1),
            b'R' => {
                let sub = format!("{:02}:{:02}", tm.tm_hour, tm.tm_min);
                emit_str!(sub.into_bytes());
            }
            b'r' => {
                let f = langinfo(libc::T_FMT_AMPM);
                if f.is_empty() {
                    let sub = format!(
                        "{:02}:{:02}:{:02} {}",
                        tm.tm_hour % 12 + if tm.tm_hour % 12 == 0 { 12 } else { 0 },
                        tm.tm_min,
                        tm.tm_sec,
                        if tm.tm_hour < 12 { "AM" } else { "PM" }
                    );
                    emit_str!(sub.into_bytes());
                } else {
                    fprintftime_up(&f, when, out, to_uppcase);
                }
            }
            b'S' => emit_num!(tm.tm_sec as i64, 2),
            b's' => emit_num!(when.sec, 1),
            b'T' => {
                let sub = format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec);
                emit_str!(sub.into_bytes());
            }
            b't' => out.push(b'\t'),
            b'u' => emit_num!(((tm.tm_wday + 6) % 7 + 1) as i64, 1),
            b'U' => emit_num!(week_num(tm, false) as i64, 2),
            b'V' => emit_num!(isoywd.0, 2),
            b'g' => emit_num!(isoywd.1 % 100, 2),
            b'G' => emit_num!(isoywd.1, 4),
            b'W' => emit_num!(week_num(tm, true) as i64, 2),
            b'w' => emit_num!(tm.tm_wday as i64, 1),
            b'Y' => emit_num!(year, 4),
            b'y' => emit_num!(year % 100, 2),
            b'Z' => {
                if change_case {
                    to_uppcase = false;
                    to_lowcase = true;
                }
                let z = unsafe {
                    let p = tzname[if tm.tm_isdst > 0 { 1 } else { 0 }];
                    if p.is_null() {
                        Vec::new()
                    } else {
                        std::ffi::CStr::from_ptr(p).to_bytes().to_vec()
                    }
                };
                emit_str!(z);
            }
            b':' => {
                // conv was ':'; count extra colons then require 'z'.
                let mut extra = 0usize;
                while i + extra < format.len() && format[i + extra] == b':' {
                    extra += 1;
                }
                let total = 1 + extra; // incl. the ':' conv itself
                i += extra;
                if i >= format.len() || format[i] != b'z' {
                    // bad_format: emit literal from '%' through here
                    out.extend_from_slice(&format[start..=i.min(format.len() - 1)]);
                    continue;
                }
                i += 1; // consume 'z'
                if tm.tm_isdst < 0 {
                    continue;
                }
                let diff = tm.tm_gmtoff;
                let neg = diff < 0 || (diff == 0 && zone_starts_neg());
                let a = diff.abs();
                let (hh, mm, ss) = (a / 3600, (a % 3600) / 60, a % 60);
                let sign = if neg { b'-' } else { b'+' };
                match total {
                    1 => out.extend_from_slice(
                        &format!("{}{:02}:{:02}", sign as char, hh, mm).into_bytes(),
                    ),
                    2 => out.extend_from_slice(
                        &format!("{}{:02}:{:02}:{:02}", sign as char, hh, mm, ss).into_bytes(),
                    ),
                    _ => {
                        if ss != 0 {
                            out.extend_from_slice(
                                &format!("{}{:02}:{:02}:{:02}", sign as char, hh, mm, ss)
                                    .into_bytes(),
                            );
                        } else if mm != 0 {
                            out.extend_from_slice(
                                &format!("{}{:02}:{:02}", sign as char, hh, mm).into_bytes(),
                            );
                        } else {
                            out.extend_from_slice(
                                &format!("{}{:02}", sign as char, hh).into_bytes(),
                            );
                        }
                    }
                }
            }
            b'z' => {
                if tm.tm_isdst < 0 {
                    continue;
                }
                let diff = tm.tm_gmtoff;
                let neg = diff < 0 || (diff == 0 && zone_starts_neg());
                let a = diff.abs();
                let (hh, mm) = (a / 3600, (a % 3600) / 60);
                let sign = if neg { b'-' } else { b'+' };
                // width default for %z is 5 with '0' pad
                let s = vec![
                    sign,
                    b'0' + (hh / 10) as u8,
                    b'0' + (hh % 10) as u8,
                    b'0' + (mm / 10) as u8,
                    b'0' + (mm % 10) as u8,
                ];
                // %z goes through width_add (pad==0 → space pad)
                out.extend_from_slice(&pad_width(s, p_txt, w));
            }
            _ => {
                // unknown → literal directive
                out.extend_from_slice(&format[start..i]);
            }
        }
    }
}

extern "C" {
    static tzname: [*mut libc::c_char; 2];
}

fn zone_starts_neg() -> bool {
    unsafe {
        let z = tzname[0];
        if z.is_null() {
            return false;
        }
        *z == b'-' as i8
    }
}

fn iso_week_date(year: i64, yday: i64, wday: i64) -> (i64, i64) {
    // ISO 8601 week: week 1 contains first Thursday.
    // wday: 0=Sun..6=Sat → iso weekday 1=Mon..7=Sun
    let iso_wday = ((wday + 6) % 7) + 1;
    // Thursday of current week:
    let thursday_yday = yday - iso_wday + 4;
    let _thursday_year = if thursday_yday < 1 {
        year - 1
    } else if thursday_yday > days_in_year(year) {
        year + 1
    } else {
        year
    };
    // week number = (yday_of_thursday_in_its_year - 1)/7 + 1
    let ty = thursday_yday;
    let ty_year = if ty < 1 { days_in_year(year - 1) } else { ty };
    let _ = ty_year;
    // simpler: week = (ordinal day of thursday)/7 + 1 where ordinal
    // counts from year's first Thursday... use standard formula:
    let week = (yday - iso_wday + 10) / 7;
    let (mut wy, mut ww) = (year, week);
    if week < 1 {
        wy = year - 1;
        ww = iso_weeks_in_year(wy);
    } else if week > iso_weeks_in_year(year) {
        wy = year + 1;
        ww = 1;
    }
    (ww, wy)
}

fn days_in_year(y: i64) -> i64 {
    if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 {
        366
    } else {
        365
    }
}

fn iso_weeks_in_year(y: i64) -> i64 {
    // 53 if Jan 1 is Thursday, or leap year and Jan 1 is Wednesday
    let jan1 = (y + (y - 1) / 4 - (y - 1) / 100 + (y - 1) / 400) % 7; // 0=Sun
    let jan1 = ((jan1 % 7) + 7) % 7;
    if jan1 == 4 || (jan1 == 3 && days_in_year(y) == 366) {
        53
    } else {
        52
    }
}

/// %U/%W week numbers: week 1 starts with first Sunday (U) /
/// first Monday (W); earlier days are week 0.
fn week_num(tm: &libc::tm, monday_start: bool) -> i32 {
    let yday = tm.tm_yday as i64;
    let jan1 = (tm.tm_wday as i64 - yday).rem_euclid(7); // 0=Sun
    let offset = if monday_start {
        // first Monday: jan1→Mon offset
        let jan1_mon = (jan1 + 6) % 7; // 0=Mon
        (7 - jan1_mon) % 7
    } else {
        (7 - jan1) % 7 // first Sunday (jan1 0=Sun)
    };
    if yday < offset {
        0
    } else {
        ((yday - offset) / 7 + 1) as i32
    }
}

// ==================================================================
// pr.c — page/column formatter engine
// ==================================================================

const COLUMNS_OPTION: i32 = 256; // CHAR_MAX + 1
const PAGES_OPTION: i32 = 257;

const OPT_COLUMNS: i32 = COLUMNS_OPTION;
const OPT_PAGES: i32 = PAGES_OPTION;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ColStatus {
    Open,
    FfFound,
    OnHold,
    Closed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PFn {
    ReadLine,
    PrintStored,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CFn {
    StoreChar,
    PrintChar,
}

/// Buffered input stream mirroring stdio FILE* semantics: getc,
/// one-char ungetc pushback, sticky read-error indicator (ferror).
struct F {
    inner: FInner,
    pushed: i32, // -1 = none, else byte value (ungetc guarantees 1)
    err: i32,    // errno captured on read error (ferror indicator)
}

enum FInner {
    Stdin(std::io::Stdin),
    File(std::fs::File, i32 /* raw fd */),
}

impl F {
    fn stdin() -> Self {
        F {
            inner: FInner::Stdin(std::io::stdin()),
            pushed: -1,
            err: 0,
        }
    }
    fn open(path: &[u8]) -> std::io::Result<Self> {
        use std::os::unix::ffi::OsStrExt;
        let p = std::ffi::OsStr::from_bytes(path);
        let f = std::fs::File::open(p)?;
        let fd = {
            use std::os::unix::io::AsRawFd;
            f.as_raw_fd()
        };
        Ok(F {
            inner: FInner::File(f, fd),
            pushed: -1,
            err: 0,
        })
    }
    fn getc(&mut self) -> i32 {
        if self.pushed >= 0 {
            let c = self.pushed;
            self.pushed = -1;
            return c;
        }
        if self.err != 0 {
            return -1; // sticky error: stdio keeps returning EOF
        }
        let mut b = [0u8; 1];
        let r = match &mut self.inner {
            FInner::Stdin(s) => {
                use std::io::Read;
                s.read(&mut b)
            }
            FInner::File(f, _) => {
                use std::io::Read;
                f.read(&mut b)
            }
        };
        match r {
            Ok(0) => -1,
            Ok(_) => b[0] as i32,
            Err(e) => {
                self.err = e.raw_os_error().unwrap_or(libc::EIO);
                -1
            }
        }
    }
    fn ungetc(&mut self, c: i32) {
        if (0..=255).contains(&c) {
            self.pushed = c;
        }
    }
    fn raw_fd(&self) -> i32 {
        match &self.inner {
            FInner::Stdin(_) => 0,
            FInner::File(_, fd) => *fd,
        }
    }
    fn is_stdin(&self) -> bool {
        matches!(self.inner, FInner::Stdin(_))
    }
}

struct Column {
    name: Vec<u8>,
    status: ColStatus,
    fp: Option<std::rc::Rc<std::cell::RefCell<F>>>,
    print_func: PFn,
    char_func: CFn,
    current_line: i64,
    lines_stored: i64,
    lines_to_print: i64,
    start_position: i64,
    numbered: bool,
    full_page_printed: bool,
}

impl Column {
    fn dummy() -> Self {
        Column {
            name: Vec::new(),
            status: ColStatus::Closed,
            fp: None,
            print_func: PFn::ReadLine,
            char_func: CFn::PrintChar,
            current_line: 0,
            lines_stored: 0,
            lines_to_print: 0,
            start_position: 0,
            numbered: false,
            full_page_printed: false,
        }
    }
}

/// All of pr.c's file-scope state, carried in one struct.
struct Pr {
    prog: Vec<u8>,
    // flags
    parallel_files: bool,
    align_empty_cols: bool,
    empty_line: bool,
    ff_only: bool,
    explicit_columns: bool,
    extremities: bool,
    keep_ff: bool,
    print_a_ff: bool,
    print_a_header: bool,
    use_form_feed: bool,
    have_read_stdin: bool,
    print_across_flag: bool,
    storing_columns: bool,
    balance_columns: bool,
    truncate_lines: bool,
    join_lines: bool,
    untabify_input: bool,
    tabify_output: bool,
    numbered_lines: bool,
    skip_count: bool,
    use_esc_sequence: bool,
    use_cntrl_prefix: bool,
    double_space: bool,
    ignore_failed_opens: bool,
    use_col_separator: bool,
    pad_vertically: bool,
    failed_opens: bool,
    // ints
    lines_per_page: i64,
    lines_per_body: i64,
    chars_per_line: i64,
    chars_per_column: i64,
    input_tab_char: u8,
    chars_per_input_tab: i64,
    output_tab_char: u8,
    chars_per_output_tab: i64,
    spaces_not_printed: i64,
    chars_per_margin: i64,
    output_position: i64,
    input_position: i64,
    columns: usize,
    first_page_number: u64,
    last_page_number: u64,
    files_ready_to_read: i64,
    page_number: u64,
    line_number: i64,
    line_count: i64,
    start_line_num: i64,
    chars_per_number: i64,
    number_width: i64,
    total_files: i64,
    separators_not_printed: i64,
    padding_not_printed: i64,
    col_sep_length: i64,
    header_width_available: i64,
    last_line: bool,
    // buffers/strings
    number_separator: u8,
    col_sep_string: Vec<u8>,
    column_separator: Vec<u8>,
    line_separator: Vec<u8>,
    custom_header: Option<Vec<u8>>,
    date_format: Vec<u8>,
    date_text: Vec<u8>,
    file_text: Vec<u8>,
    number_buff: Vec<u8>,
    clump_buff: Vec<u8>,
    column_vector: Vec<Column>,
    buff: Vec<u8>,
    buff_current: usize,
    buff_allocated: usize,
    line_vector: Vec<i64>,
    end_vector: Vec<i64>,
}

impl Pr {
    fn new(prog: Vec<u8>) -> Self {
        Pr {
            prog,
            parallel_files: false,
            align_empty_cols: false,
            empty_line: false,
            ff_only: false,
            explicit_columns: false,
            extremities: true,
            keep_ff: false,
            print_a_ff: false,
            print_a_header: false,
            use_form_feed: false,
            have_read_stdin: false,
            print_across_flag: false,
            storing_columns: true,
            balance_columns: false,
            truncate_lines: false,
            join_lines: false,
            untabify_input: false,
            tabify_output: false,
            numbered_lines: false,
            skip_count: true,
            use_esc_sequence: false,
            use_cntrl_prefix: false,
            double_space: false,
            ignore_failed_opens: false,
            use_col_separator: false,
            pad_vertically: false,
            failed_opens: false,
            lines_per_page: 66,
            lines_per_body: 0,
            chars_per_line: 72,
            chars_per_column: 0,
            input_tab_char: b'\t',
            chars_per_input_tab: 8,
            output_tab_char: b'\t',
            chars_per_output_tab: 8,
            spaces_not_printed: 0,
            chars_per_margin: 0,
            output_position: 0,
            input_position: 0,
            columns: 1,
            first_page_number: 0,
            last_page_number: u64::MAX,
            files_ready_to_read: 0,
            page_number: 0,
            line_number: 0,
            line_count: 1,
            start_line_num: 1,
            chars_per_number: 5,
            number_width: 0,
            total_files: 0,
            separators_not_printed: 0,
            padding_not_printed: 0,
            col_sep_length: 0,
            header_width_available: 0,
            last_line: false,
            number_separator: b'\t',
            col_sep_string: Vec::new(),
            column_separator: b" ".to_vec(),
            line_separator: b"\t".to_vec(),
            custom_header: None,
            date_format: Vec::new(),
            date_text: Vec::new(),
            file_text: Vec::new(),
            number_buff: Vec::new(),
            clump_buff: vec![0u8; 16],
            column_vector: Vec::new(),
            buff: Vec::new(),
            buff_current: 0,
            buff_allocated: 0,
            line_vector: Vec::new(),
            end_vector: Vec::new(),
        }
    }
}

/// putchar(3) — append to the buffered stdout (OUT_BUF thread-local).
fn pout(c: u8) {
    OUT_BUF.with(|o| o.borrow_mut().push(c));
}

fn pouts(s: &[u8]) {
    OUT_BUF.with(|o| o.borrow_mut().extend_from_slice(s));
}

/// error(3): "prog: msg[: strerror]\n" on stderr; exits when status != 0.
fn error_msg(prog: &[u8], status: i32, err: i32, body: &[u8]) {
    let mut m = prog.to_vec();
    m.extend_from_slice(b": ");
    m.extend_from_slice(body);
    if err != 0 {
        m.extend_from_slice(b": ");
        m.extend_from_slice(&errno_str(err));
    }
    m.push(b'\n');
    stderr_write(&m);
    if status != 0 {
        xexit(status);
    }
}

fn integer_overflow(prog: &[u8]) -> ! {
    error_msg(prog, 1, 0, b"integer overflow");
    unreachable!()
}

/// __xstrtol signed path for base-10 with empty valid-suffixes
/// (getoptarg/getoptnum always pass ""). Returns (value, err).
fn xstrtoimax_s10(s: &[u8]) -> (i64, u8) {
    let mut i = 0usize;
    while i < s.len() && s[i].is_ascii_whitespace() {
        i += 1;
    }
    let mut neg = false;
    if i < s.len() && (s[i] == b'-' || s[i] == b'+') {
        neg = s[i] == b'-';
        i += 1;
    }
    let dstart = i;
    let mut v: i128 = 0;
    let mut of = false;
    while i < s.len() && s[i].is_ascii_digit() {
        v = v.saturating_mul(10).saturating_add((s[i] - b'0') as i128);
        if v > (i64::MAX as i128) + 1 {
            of = true;
        }
        i += 1;
    }
    if i == dstart {
        return (0, LINV);
    }
    let mut err = if of { LOVER } else { LOK };
    let mut val: i128 = if neg { -v } else { v };
    if of {
        val = if neg {
            i64::MIN as i128
        } else {
            i64::MAX as i128
        };
    }
    if i < s.len() {
        err |= LSFX;
    }
    (clamp_i64(val), err)
}

/// xdectoimax(n_str, min, INT_MAX, "", errfmt, 0) — __xnumtoint.
/// Exits(1) with the GNU diagnostic on any parse/range error.
fn xdectoimax(prog: &[u8], n_str: &[u8], min: i64, errfmt: &[u8]) -> i64 {
    const INT_MAX: i64 = i32::MAX as i64;
    let (tnum, mut s_err) = xstrtoimax_s10(n_str);
    let mut en: i32 = 0;
    if s_err == LOK {
        if tnum < min || tnum > INT_MAX {
            s_err = LOVER;
            en = if tnum > INT_MAX / 2 || tnum < (i32::MIN as i64) / 2 {
                libc::EOVERFLOW
            } else {
                libc::ERANGE
            };
        }
    } else if s_err == LOVER {
        en = libc::EOVERFLOW;
    } else if s_err == (LSFX | LOVER) {
        en = 0;
    }
    if s_err != LOK {
        let mut body = errfmt.to_vec();
        body.extend_from_slice(b": ");
        body.extend_from_slice(&quote_locale(n_str));
        // EINVAL → 0 (never produced here); others pass through.
        error_msg(prog, 1, if en == libc::EINVAL { 0 } else { en }, &body);
    }
    tnum
}

// getoptnum(): parse with min bound, INT_MAX max.
/// getoptarg(): parse -scNNN style option arguments.
fn getoptarg(prog: &[u8], arg0: &[u8], switch_char: u8, character: &mut u8, number: &mut i64) {
    if arg0.is_empty() {
        let mut body = format!("'-{}': Invalid argument: ", switch_char as char).into_bytes();
        body.extend_from_slice(&quote_locale(arg0));
        error_msg(prog, 0, 0, &body);
        usage_fail(prog);
    }
    let mut arg = arg0;
    if !arg[0].is_ascii_digit() {
        *character = arg[0];
        arg = &arg[1..];
    }
    if !arg.is_empty() {
        let (tmp_long, e) = xstrtoimax_s10(arg);
        let mut e2 = e;
        if e2 == LOK {
            if tmp_long <= 0 {
                e2 = LINV;
            } else if tmp_long > i32::MAX as i64 {
                e2 = LOVER;
            }
        }
        if e2 != LOK {
            let mut body = format!(
                "'-{}' extra characters or invalid number in the argument: ",
                switch_char as char
            )
            .into_bytes();
            body.extend_from_slice(&quote_locale(arg));
            error_msg(
                prog,
                0,
                if e2 & LOVER != 0 { libc::EOVERFLOW } else { 0 },
                &body,
            );
            usage_fail(prog);
        }
        *number = tmp_long;
    }
}

/// separator_string(): -S optarg length check.
fn separator_string(prog: &[u8], optarg_s: &[u8]) -> (Vec<u8>, i64) {
    if optarg_s.len() > i32::MAX as usize {
        integer_overflow(prog);
    }
    (optarg_s.to_vec(), optarg_s.len() as i64)
}

/// first_last_page(): parse FIRST[:LAST] for +FIRST_PAGE / --pages.
/// Returns Some((first,last)) on success, None on "not a page range".
/// Fatal errors (bad number syntax) exit via xstrtol_fatal.
fn first_last_page(pr: &Pr, oi: i32, c: i32, pages: &[u8]) -> Option<(u64, u64)> {
    let (first, err, pos) = xstrtoumax_ptr(pages, b"");
    if err != LOK && err != LSFX {
        xstrtol_fatal(pr, err, oi, c, pages);
    }
    if pos == 0 || first == 0 {
        return None;
    }
    let mut last = u64::MAX;
    let mut pend = pos;
    if pend < pages.len() && pages[pend] == b':' {
        let p1 = pend + 1;
        let (l, err2, pos2) = xstrtoumax_ptr(&pages[p1..], b"");
        if err2 != LOK {
            xstrtol_fatal(pr, err2, oi, c, pages);
        }
        pend = p1 + pos2;
        if pos2 == 0 || l < first {
            return None;
        }
        last = l;
    }
    if pend < pages.len() {
        return None;
    }
    Some((first, last))
}

/// xstrtol_fatal(): report xstrtol error and exit(1).
fn xstrtol_fatal(pr: &Pr, err: u8, opt_idx: i32, c: i32, arg: &[u8]) -> ! {
    let (hyphens, option): (Vec<u8>, Vec<u8>) = if opt_idx >= 0 {
        let name = LONGOPTS
            .get(opt_idx as usize)
            .map(|l| l.name.to_vec())
            .unwrap_or_default();
        (b"--".to_vec(), name)
    } else {
        let h: &[u8] = if opt_idx == -2 { b"" } else { b"-" };
        (h.to_vec(), vec![c as u8])
    };
    let msgid: &[u8] = if err & LSFX != 0 {
        b"invalid suffix in %s%s argument '%s'"
    } else if err == LOVER {
        b"%s%s argument '%s' too large"
    } else {
        b"invalid %s%s argument '%s'"
    };
    // format msgid with hyphens/option/arg (raw '%s', no quoting)
    let mut body = Vec::new();
    let mut mi = 0usize;
    let args: [&[u8]; 3] = [&hyphens, &option, arg];
    let mut ai = 0usize;
    while mi < msgid.len() {
        if msgid[mi] == b'%' && mi + 1 < msgid.len() && msgid[mi + 1] == b's' {
            body.extend_from_slice(args[ai]);
            ai += 1;
            mi += 2;
        } else {
            body.push(msgid[mi]);
            mi += 1;
        }
    }
    error_msg(&pr.prog, 1, 0, &body);
    unreachable!()
}

impl Pr {
    /// cols_ready_to_print()
    fn cols_ready_to_print(&self) -> usize {
        let mut n = 0usize;
        for q in &self.column_vector {
            if q.status == ColStatus::Open
                || q.status == ColStatus::FfFound
                || (self.storing_columns && q.lines_stored > 0 && q.lines_to_print > 0)
            {
                n += 1;
            }
        }
        n
    }

    /// init_parameters(number_of_files)
    fn init_parameters(&mut self, number_of_files: i64) {
        let mut chars_used_by_number = 0i64;

        self.lines_per_body = self.lines_per_page - 5 - 5; // lines_per_header/footer
        if self.lines_per_body <= 0 {
            self.extremities = false;
            self.keep_ff = true;
        }
        if !self.extremities {
            self.lines_per_body = self.lines_per_page;
        }
        if self.double_space {
            self.lines_per_body = (self.lines_per_body / 2).max(1);
        }
        if number_of_files == 0 {
            self.parallel_files = false;
        }
        if self.parallel_files {
            self.columns = number_of_files as usize;
        }
        if self.storing_columns {
            self.balance_columns = true;
        }
        if self.columns > 1 {
            if !self.use_col_separator {
                if self.join_lines {
                    self.col_sep_string = self.line_separator.clone();
                } else {
                    self.col_sep_string = self.column_separator.clone();
                }
                self.col_sep_length = 1;
                self.use_col_separator = true;
            } else if !self.join_lines
                && self.col_sep_length == 1
                && self.col_sep_string.first() == Some(&b'\t')
            {
                self.col_sep_string = self.column_separator.clone();
            }
            self.truncate_lines = true;
            if !(self.col_sep_length == 1 && self.col_sep_string.first() == Some(&b'\t')) {
                self.untabify_input = true;
            }
            self.tabify_output = true;
        } else {
            self.storing_columns = false;
        }
        if self.join_lines {
            self.truncate_lines = false;
        }
        if self.numbered_lines {
            let chars_per_default_tab = 8i64;
            self.line_count = self.start_line_num;
            self.number_width = if self.number_separator == b'\t' {
                self.chars_per_number
                    + Self::tab_width(chars_per_default_tab, self.chars_per_number)
            } else {
                self.chars_per_number + 1
            };
            if self.parallel_files {
                chars_used_by_number = self.number_width;
            }
        }
        // ckd_mul/ckd_sub: saturating to INT_MAX/0 like gnulib ckd_*.h
        let sep_chars = self
            .columns
            .checked_sub(1)
            .and_then(|d| d.checked_mul(self.col_sep_length.max(0) as usize))
            .map(|v| v.min(i32::MAX as usize) as i64)
            .unwrap_or(i32::MAX as i64);
        let useful_chars = (self.chars_per_line - chars_used_by_number - sep_chars).max(0);
        self.chars_per_column = useful_chars / self.columns as i64;
        if self.chars_per_column < 1 {
            error_msg(&self.prog.clone(), 1, 0, b"page width too narrow");
        }
        if self.numbered_lines {
            // xmalloc(MAX(chars_per_number, INT_STRLEN_BOUND(line_number)) + 1)
            // line_number==0 at this point → bound ~12 for int
            let bound = 12i64.max(self.chars_per_number) as usize + 1;
            self.number_buff = vec![0u8; bound];
        }
        // clump_buff = xmalloc(MAX(8, chars_per_input_tab))
        let n = 8i64.max(self.chars_per_input_tab);
        self.clump_buff = vec![0u8; n as usize];
    }

    fn tab_width(c: i64, h: i64) -> i64 {
        c - (h % c)
    }

    fn pos_after_tab(c: i64, h: i64) -> i64 {
        h + Self::tab_width(c, h)
    }

    /// Self::mbswidth(string, 0) — display width per gnulib mbswidth.
    fn mbswidth(s: &[u8]) -> i64 {
        if unibyte_locale() {
            let mut width = 0i64;
            for &c in s {
                // SAFETY: isprint/iscntrl take int in unsigned-char range.
                let ci = c as i32;
                let (p, n) = unsafe { (libc::isprint(ci), libc::iscntrl(ci)) };
                if p != 0 || n == 0 {
                    width += 1;
                }
            }
            return width;
        }
        // MB_CUR_MAX > 1 path: ASCII printable fast path, else mbrtowc.
        let mut width = 0i64;
        let mut i = 0usize;
        while i < s.len() {
            let c = s[i];
            if c.is_ascii() {
                // printable ASCII (0x20..=0x7e)
                if (0x20..=0x7e).contains(&c) {
                    width += 1;
                }
                // other ASCII: falls to mbrtowc path? gnulib's fast path
                // covers only printable ASCII; control chars go through
                // mbrtowc → wcwidth(-1) → iswcntrl → +0. Same result: +0.
                i += 1;
                continue;
            }
            // decode one multibyte char
            let mut wc: libc::wchar_t = 0;
            let mut st: libc::mbstate_t = unsafe { std::mem::zeroed() };
            // SAFETY: mbrtowc with valid buffers; st zeroed per char like
            // gnulib's mbszero.
            let n = unsafe {
                mbrtowc(
                    &mut wc,
                    s[i..].as_ptr() as *const libc::c_char,
                    s.len() - i,
                    &mut st,
                )
            };
            if n == usize::MAX {
                // invalid sequence: +1 per byte
                width += 1;
                i += 1;
                continue;
            }
            if n == usize::MAX - 1 {
                // incomplete at end: +1 total, consume rest
                width += 1;
                break;
            }
            let bytes = if n == 0 { 1 } else { n };
            // SAFETY: wcwidth/iswcntrl on wchar_t.
            let (w, cntrl) = unsafe { (wcwidth(wc), iswcntrl(wc as u32)) };
            if w >= 0 {
                width += w as i64;
            } else if cntrl == 0 {
                width += 1;
            }
            i += bytes;
        }
        width
    }

    /// open_file(name, p) → bool
    fn open_file(&mut self, name: &[u8], col: usize) -> bool {
        let is_stdin = name == b"-";
        let fp = if is_stdin {
            Some(std::rc::Rc::new(std::cell::RefCell::new(F::stdin())))
        } else {
            match F::open(name) {
                Ok(f) => Some(std::rc::Rc::new(std::cell::RefCell::new(f))),
                Err(_) => None,
            }
        };
        match fp {
            None => {
                self.failed_opens = true;
                if !self.ignore_failed_opens {
                    let e = errno();
                    let body = quotef(name);
                    // error(0, errno, "%s", quotef(name))
                    let mut m = self.prog.clone();
                    m.extend_from_slice(b": ");
                    m.extend_from_slice(&body);
                    m.extend_from_slice(b": ");
                    m.extend_from_slice(&errno_str(e));
                    m.push(b'\n');
                    stderr_write(&m);
                }
                false
            }
            Some(f) => {
                {
                    let b = f.borrow();
                    if b.is_stdin() {
                        self.have_read_stdin = true;
                    }
                }
                let c = &mut self.column_vector[col];
                c.name = if is_stdin {
                    "standard input".as_bytes().to_vec()
                } else {
                    name.to_vec()
                };
                c.fp = Some(f);
                c.status = ColStatus::Open;
                c.full_page_printed = false;
                self.total_files += 1;
                true
            }
        }
    }

    /// init_header(filename, desc) — desc<0 → current time; else fstat mtime.
    fn init_header(&mut self, filename: &[u8], desc: i32) {
        // STREQ(filename, "-") → desc = -1
        let desc = if filename == b"-" { -1 } else { desc };
        let (sec, nsec);
        if desc >= 0 {
            // fstat(desc) → st_mtim
            unsafe {
                let mut st: libc::stat = std::mem::zeroed();
                if libc::fstat(desc, &mut st) == 0 {
                    sec = st.st_mtime as i64;
                    nsec = st.st_mtime_nsec as i64;
                } else {
                    let t = Self::gettime();
                    sec = t.0;
                    nsec = t.1;
                }
            }
        } else {
            let t = Self::gettime();
            sec = t.0;
            nsec = t.1;
        }
        // localtime_rz(localtz, &sec, &tm)
        let tm_opt = local_tm(sec);
        let mut date_buf: Vec<u8> = Vec::new();
        match tm_opt {
            Some(tm) => {
                let when = Tm { sec, nsec, tm };
                fprintftime(&self.date_format.clone(), &when, &mut date_buf);
            }
            None => {
                // sprintf "%s.%09d", timetostr(sec), ns
                date_buf = format!("{}.{:09}", sec, nsec).into_bytes();
            }
        }
        self.date_text = date_buf;
        self.file_text = if let Some(h) = &self.custom_header {
            h.clone()
        } else if desc < 0 {
            Vec::new()
        } else {
            filename.to_vec()
        };
        self.header_width_available =
            self.chars_per_line - Self::mbswidth(&self.date_text) - Self::mbswidth(&self.file_text);
    }

    /// Self::gettime(): CLOCK_REALTIME → (sec, nsec)
    fn gettime() -> (i64, i64) {
        unsafe {
            let mut ts: libc::timespec = std::mem::zeroed();
            if libc::clock_gettime(libc::CLOCK_REALTIME, &mut ts) == 0 {
                (ts.tv_sec as i64, ts.tv_nsec as i64)
            } else {
                // gettimeofday fallback
                let mut tv: libc::timeval = std::mem::zeroed();
                libc::gettimeofday(&mut tv, std::ptr::null_mut());
                (tv.tv_sec as i64, tv.tv_usec as i64 * 1000)
            }
        }
    }

    /// init_fps(number_of_files, av) → bool
    fn init_fps(&mut self, number_of_files: i64, av: &[Vec<u8>]) -> bool {
        self.total_files = 0;
        self.column_vector.clear();
        self.column_vector.resize_with(self.columns, Column::dummy);

        if self.parallel_files {
            let mut files_left = number_of_files;
            let mut aidx = 0usize;
            let mut p = 0usize;
            while files_left > 0 {
                files_left -= 1;
                let name = av[aidx].clone();
                aidx += 1;
                if !self.open_file(&name, p) {
                    self.columns -= 1;
                    // --p: reuse slot for next file
                } else {
                    p += 1;
                }
            }
            self.column_vector.truncate(self.columns);
            if self.columns == 0 {
                return false;
            }
            self.init_header(b"", -1);
        } else {
            if number_of_files > 0 {
                let name = av[0].clone();
                if !self.open_file(&name, 0) {
                    return false;
                }
                // init_header(*av, fileno(p->fp))
                let fd = self.column_vector[0]
                    .fp
                    .as_ref()
                    .map(|f| f.borrow().raw_fd())
                    .unwrap_or(-1);
                self.init_header(&name, fd);
                self.column_vector[0].lines_stored = 0;
            } else {
                let c = &mut self.column_vector[0];
                c.name = "standard input".as_bytes().to_vec();
                c.fp = Some(std::rc::Rc::new(std::cell::RefCell::new(F::stdin())));
                self.have_read_stdin = true;
                c.status = ColStatus::Open;
                c.full_page_printed = false;
                self.total_files += 1;
                self.init_header(b"", -1);
                self.column_vector[0].lines_stored = 0;
            }
            // remaining columns share first file's name/fp
            let firstname = self.column_vector[0].name.clone();
            let firstfp = self.column_vector[0].fp.clone();
            for i in 1..self.columns {
                let c = &mut self.column_vector[i];
                c.name = firstname.clone();
                c.fp = firstfp.clone();
                c.status = ColStatus::Open;
                c.full_page_printed = false;
                c.lines_stored = 0;
            }
        }
        self.files_ready_to_read = self.total_files;
        true
    }

    /// init_funcs(): set print_func/char_func/start_position per column.
    fn init_funcs(&mut self) {
        let mut h = self.chars_per_margin;
        let mut h_next;
        if !self.truncate_lines {
            h_next = 0; // ANYWHERE
        } else {
            h_next = if self.parallel_files && self.numbered_lines {
                h + self.chars_per_column + self.number_width
            } else {
                h + self.chars_per_column
            };
        }
        h += self.col_sep_length;

        // all but rightmost column
        for i in 0..self.columns.saturating_sub(1) {
            if self.storing_columns {
                self.column_vector[i].char_func = CFn::StoreChar;
                self.column_vector[i].print_func = PFn::PrintStored;
            } else {
                self.column_vector[i].char_func = CFn::PrintChar;
                self.column_vector[i].print_func = PFn::ReadLine;
            }
            self.column_vector[i].numbered =
                self.numbered_lines && (!self.parallel_files || i == 0);
            self.column_vector[i].start_position = h;
            if !self.truncate_lines {
                h = 0;
                h_next = 0;
            } else {
                h = h_next + self.col_sep_length;
                h_next = h + self.chars_per_column;
            }
        }
        // rightmost column
        let i = self.columns - 1;
        if self.storing_columns && self.balance_columns {
            self.column_vector[i].char_func = CFn::StoreChar;
            self.column_vector[i].print_func = PFn::PrintStored;
        } else {
            self.column_vector[i].char_func = CFn::PrintChar;
            self.column_vector[i].print_func = PFn::ReadLine;
        }
        self.column_vector[i].numbered = self.numbered_lines && (!self.parallel_files || i == 0);
        self.column_vector[i].start_position = h;
    }

    /// getc on column i's stream.
    fn col_getc(&mut self, i: usize) -> i32 {
        let fp = match &self.column_vector[i].fp {
            Some(f) => f.clone(),
            None => return -1,
        };
        let r = fp.borrow_mut().getc();
        r
    }

    fn col_ungetc(&mut self, i: usize, c: i32) {
        if let Some(f) = &self.column_vector[i].fp {
            f.borrow_mut().ungetc(c);
        }
    }

    /// close_file(p)
    fn close_file(&mut self, i: usize) {
        if self.column_vector[i].status == ColStatus::Closed {
            return;
        }
        let err;
        let is_stdin;
        {
            let f = match &self.column_vector[i].fp {
                Some(f) => f.clone(),
                None => {
                    self.column_vector[i].status = ColStatus::Closed;
                    self.column_vector[i].lines_to_print = 0;
                    if !self.parallel_files {
                        for q in self.column_vector.iter_mut() {
                            q.status = ColStatus::Closed;
                            if q.lines_stored == 0 {
                                q.lines_to_print = 0;
                            }
                        }
                    }
                    self.files_ready_to_read -= 1;
                    return;
                }
            };
            let mut b = f.borrow_mut();
            is_stdin = b.is_stdin();
            err = b.err;
            if is_stdin {
                b.err = 0; // clearerr(stdin)
                b.pushed = -1;
            } else {
                // fclose: read errors already captured; File drop is infallible
                // for read streams — GNU checks fclose() result only when no
                // prior error; Rust has no close() failure for read-only.
            }
        }
        if err != 0 {
            let name = self.column_vector[i].name.clone();
            let mut m = self.prog.clone();
            m.extend_from_slice(b": ");
            m.extend_from_slice(&quotef(&name));
            m.extend_from_slice(b": ");
            m.extend_from_slice(&errno_str(err));
            m.push(b'\n');
            stderr_write(&m);
            xexit(1);
        }
        if !self.parallel_files {
            for q in self.column_vector.iter_mut() {
                q.status = ColStatus::Closed;
                if q.lines_stored == 0 {
                    q.lines_to_print = 0;
                }
            }
        } else {
            self.column_vector[i].status = ColStatus::Closed;
            self.column_vector[i].lines_to_print = 0;
        }
        self.files_ready_to_read -= 1;
    }

    /// hold_file(p) — hit a form feed.
    fn hold_file(&mut self, i: usize) {
        if !self.parallel_files {
            for q in self.column_vector.iter_mut() {
                q.status = if self.storing_columns {
                    ColStatus::FfFound
                } else {
                    ColStatus::OnHold
                };
            }
        } else {
            self.column_vector[i].status = ColStatus::OnHold;
        }
        self.column_vector[i].lines_to_print = 0;
        self.files_ready_to_read -= 1;
    }

    /// reset_status(): ON_HOLD → OPEN at end of each page.
    fn reset_status(&mut self) {
        for q in self.column_vector.iter_mut() {
            if q.status == ColStatus::OnHold {
                q.status = ColStatus::Open;
                self.files_ready_to_read += 1;
            }
        }
        if self.storing_columns {
            if self.column_vector[0].status == ColStatus::Closed {
                self.files_ready_to_read = 0;
            } else {
                self.files_ready_to_read = 1;
            }
        }
    }

    /// print_files(number_of_files, av)
    fn print_files(&mut self, number_of_files: i64, av: &[Vec<u8>]) {
        self.init_parameters(number_of_files);
        if !self.init_fps(number_of_files, av) {
            return;
        }
        if self.storing_columns {
            self.init_store_cols();
        }
        if self.first_page_number > 1 {
            if !self.skip_to_page(self.first_page_number) {
                return;
            }
            self.page_number = self.first_page_number;
        } else {
            self.page_number = 1;
        }
        self.init_funcs();
        self.line_number = self.line_count;
        while self.print_page() {}
    }

    /// init_page(): set lines_to_print per column.
    fn init_page(&mut self) {
        if self.storing_columns {
            self.store_columns();
            for i in 0..self.columns.saturating_sub(1) {
                self.column_vector[i].lines_to_print = self.column_vector[i].lines_stored;
            }
            let last = self.columns - 1;
            if self.balance_columns {
                self.column_vector[last].lines_to_print = self.column_vector[last].lines_stored;
            } else if self.column_vector[last].status == ColStatus::Open {
                self.column_vector[last].lines_to_print = self.lines_per_body;
            } else {
                self.column_vector[last].lines_to_print = 0;
            }
        } else {
            for i in 0..self.columns {
                if self.column_vector[i].status == ColStatus::Open {
                    self.column_vector[i].lines_to_print = self.lines_per_body;
                } else {
                    self.column_vector[i].lines_to_print = 0;
                }
            }
        }
    }

    /// align_column(p): pad + separators + line number for empty columns.
    fn align_column(&mut self, i: usize) {
        self.padding_not_printed = self.column_vector[i].start_position;
        if self.col_sep_length < self.padding_not_printed {
            self.pad_across_to(self.padding_not_printed - self.col_sep_length);
            self.padding_not_printed = 0; // ANYWHERE
        }
        if self.use_col_separator {
            self.print_sep_string();
        }
        if self.column_vector[i].numbered {
            self.add_line_number(i);
        }
    }

    /// print_page() → bool (false = stop printing)
    fn print_page(&mut self) -> bool {
        self.init_page();
        if self.cols_ready_to_print() == 0 {
            return false;
        }
        if self.extremities {
            self.print_a_header = true;
        }
        self.pad_vertically = false;
        let mut pv = false;

        let mut lines_left_on_page = self.lines_per_body;
        if self.double_space {
            lines_left_on_page *= 2;
        }

        while lines_left_on_page > 0 && self.cols_ready_to_print() > 0 {
            self.output_position = 0;
            self.spaces_not_printed = 0;
            self.separators_not_printed = 0;
            self.pad_vertically = false;
            self.align_empty_cols = false;
            self.empty_line = true;

            for j in 0..self.columns {
                self.input_position = 0;
                let ltp = self.column_vector[j].lines_to_print;
                let st = self.column_vector[j].status;
                if ltp > 0 || st == ColStatus::FfFound {
                    self.ff_only = false;
                    self.padding_not_printed = self.column_vector[j].start_position;
                    let ok = match self.column_vector[j].print_func {
                        PFn::ReadLine => self.read_line(j),
                        PFn::PrintStored => self.print_stored(j),
                    };
                    if !ok {
                        self.read_rest_of_line(j);
                    }
                    pv |= self.pad_vertically;
                    self.column_vector[j].lines_to_print -= 1;
                    if self.column_vector[j].lines_to_print <= 0 && self.cols_ready_to_print() == 0
                    {
                        break;
                    }
                    // File j changed status to ON_HOLD or CLOSED
                    let st2 = self.column_vector[j].status;
                    if self.parallel_files && st2 != ColStatus::Open {
                        if self.empty_line {
                            self.align_empty_cols = true;
                        } else if st2 == ColStatus::Closed
                            || (st2 == ColStatus::OnHold && self.ff_only)
                        {
                            self.align_column(j);
                        }
                    }
                } else if self.parallel_files {
                    // ON_HOLD or CLOSED
                    if self.empty_line {
                        self.align_empty_cols = true;
                    } else {
                        self.align_column(j);
                    }
                }
                if self.use_col_separator {
                    self.separators_not_printed += 1;
                }
            }

            if self.pad_vertically {
                pout(b'\n');
                lines_left_on_page -= 1;
            }

            if self.cols_ready_to_print() == 0 && !self.extremities {
                break;
            }

            if self.double_space && pv {
                pout(b'\n');
                lines_left_on_page -= 1;
            }
        }

        if lines_left_on_page == 0 {
            for q in self.column_vector.iter_mut() {
                if q.status == ColStatus::Open {
                    q.full_page_printed = true;
                }
            }
        }

        self.pad_vertically = pv;

        if self.pad_vertically && self.extremities {
            self.pad_down(lines_left_on_page + 5); // lines_per_footer
        } else if self.keep_ff && self.print_a_ff {
            pout(0x0c);
            self.print_a_ff = false;
        }

        self.page_number += 1;
        if self.last_page_number < self.page_number {
            return false; // Stop printing with LAST_PAGE
        }
        self.reset_status();
        true
    }

    /// init_store_cols(): allocate buff/line_vector/end_vector.
    fn init_store_cols(&mut self) {
        // ckd arithmetic → integer_overflow on overflow
        let total_lines = (self.lines_per_body as i128)
            .checked_mul(self.columns as i128)
            .ok_or(())
            .unwrap_or_else(|_| integer_overflow(&self.prog));
        let total_lines = total_lines as i64;
        let total_lines_1 = total_lines
            .checked_add(1)
            .unwrap_or_else(|| integer_overflow(&self.prog));
        let cpc1 = self
            .chars_per_column
            .checked_add(1)
            .unwrap_or_else(|| integer_overflow(&self.prog));
        let chars_if_truncate = (total_lines as i128)
            .checked_mul(cpc1 as i128)
            .ok_or(())
            .unwrap_or_else(|_| integer_overflow(&self.prog))
            as i64;

        self.line_vector = vec![0i64; total_lines_1 as usize];
        self.end_vector = vec![0i64; total_lines as usize];
        let mult = if self.use_col_separator {
            2usize
        } else {
            1usize
        };
        self.buff_allocated = (chars_if_truncate as usize).saturating_mul(mult);
        self.buff = vec![0u8; self.buff_allocated];
    }

    /// store_columns(): read all but rightmost column into buff.
    fn store_columns(&mut self) {
        self.buff_current = 0;
        let mut buff_start = 0usize;
        let mut line = 0usize;

        let last_col = if self.balance_columns {
            self.columns
        } else {
            self.columns - 1
        };
        for c in self.column_vector.iter_mut().take(last_col) {
            c.lines_stored = 0;
        }

        for i in 0..last_col {
            if self.files_ready_to_read <= 0 {
                break;
            }
            self.column_vector[i].current_line = line as i64;
            let mut j = self.lines_per_body;
            while j > 0 && self.files_ready_to_read > 0 {
                j -= 1;
                if self.column_vector[i].status == ColStatus::Open {
                    self.input_position = 0;
                    let ok = self.read_line(i);
                    if !ok {
                        self.read_rest_of_line(i);
                    }
                    if self.column_vector[i].status == ColStatus::Open
                        || buff_start != self.buff_current
                    {
                        self.column_vector[i].lines_stored += 1;
                        self.line_vector[line] = buff_start as i64;
                        self.end_vector[line] = self.input_position;
                        line += 1;
                        buff_start = self.buff_current;
                    }
                }
            }
        }
        self.line_vector[line] = buff_start as i64;
        if self.balance_columns {
            self.balance(line as i64);
        }
    }

    /// balance(total_stored)
    fn balance(&mut self, total_stored: i64) {
        let cols = self.columns as i64;
        let mut first_line = 0i64;
        for i in 0..self.columns {
            let mut lines = total_stored / cols;
            if (i as i64) < total_stored % cols {
                lines += 1;
            }
            self.column_vector[i].lines_stored = lines;
            self.column_vector[i].current_line = first_line;
            first_line += lines;
        }
    }

    /// store_char(c): append to buff (grow like X2REALLOC doubling).
    fn store_char(&mut self, c: u8) {
        if self.buff_current >= self.buff_allocated {
            // X2REALLOC doubles allocated size
            let new_alloc = (self.buff_allocated * 2).max(1);
            self.buff_allocated = new_alloc;
            self.buff.resize(new_alloc, 0);
        }
        self.buff[self.buff_current] = c;
        self.buff_current += 1;
    }

    /// col_char dispatch: p->char_func(c)
    fn col_char(&mut self, i: usize, c: u8) {
        match self.column_vector[i].char_func {
            CFn::StoreChar => self.store_char(c),
            CFn::PrintChar => self.print_char(c),
        }
    }

    /// add_line_number(p)
    fn add_line_number(&mut self, i: usize) {
        // sprintf(number_buff, "%*d", chars_per_number, line_number)
        let width = self.chars_per_number as usize;
        let numstr = format!("{:>width$}", self.line_number, width = width);
        self.line_number += 1;
        // s = number_buff + (num_width - chars_per_number): last
        // chars_per_number bytes of the formatted field
        let s = &numstr.as_bytes()[numstr.len() - self.chars_per_number as usize..];
        for &c in s.iter().take(self.chars_per_number as usize) {
            self.col_char(i, c);
        }
        if self.columns > 1 {
            if self.number_separator == b'\t' {
                let mut k = self.number_width - self.chars_per_number;
                while k > 0 {
                    k -= 1;
                    self.col_char(i, b' ');
                }
            } else {
                let sep = self.number_separator;
                self.col_char(i, sep);
            }
        } else {
            let sep = self.number_separator;
            self.col_char(i, sep);
            if sep == b'\t' {
                self.output_position =
                    Self::pos_after_tab(self.chars_per_output_tab, self.output_position);
            }
        }
        if self.truncate_lines && !self.parallel_files {
            self.input_position += self.number_width;
        }
    }

    /// pad_across_to(position)
    fn pad_across_to(&mut self, position: i64) {
        let h = self.output_position;
        if self.tabify_output {
            self.spaces_not_printed = position - self.output_position;
        } else {
            let mut hh = h;
            while {
                hh += 1;
                hh <= position
            } {
                pout(b' ');
            }
            self.output_position = position;
        }
    }

    /// pad_down(lines)
    fn pad_down(&mut self, lines: i64) {
        if self.use_form_feed {
            pout(0x0c);
        } else {
            for _ in 0..lines.max(0) {
                pout(b'\n');
            }
        }
    }

    /// read_rest_of_line(p): consume to EOL/FF/EOF after truncation.
    fn read_rest_of_line(&mut self, i: usize) {
        loop {
            let c = self.col_getc(i);
            if c == b'\n' as i32 {
                break;
            } else if c == 0x0c {
                let c2 = self.col_getc(i);
                if c2 != b'\n' as i32 {
                    self.col_ungetc(i, c2);
                }
                if self.keep_ff {
                    self.print_a_ff = true;
                }
                self.hold_file(i);
                break;
            } else if c == -1 {
                self.close_file(i);
                break;
            }
        }
    }

    /// skip_read(p, column_number): read a line while skipping pages.
    fn skip_read(&mut self, i: usize, column_number: usize) {
        let mut c = self.col_getc(i);
        // FF-coincidence elimination
        if c == 0x0c && self.column_vector[i].full_page_printed {
            c = self.col_getc(i);
            if c == b'\n' as i32 {
                c = self.col_getc(i);
            }
        }
        self.column_vector[i].full_page_printed = false;
        let mut single_ff = false;
        if c == 0x0c {
            single_ff = true;
        }
        if self.last_line {
            self.column_vector[i].full_page_printed = true;
        }
        while c != b'\n' as i32 {
            if c == 0x0c {
                if self.last_line {
                    if !self.parallel_files {
                        for q in self.column_vector.iter_mut() {
                            q.full_page_printed = false;
                        }
                    } else {
                        self.column_vector[i].full_page_printed = false;
                    }
                }
                let c2 = self.col_getc(i);
                if c2 != b'\n' as i32 {
                    self.col_ungetc(i, c2);
                }
                self.hold_file(i);
                break;
            } else if c == -1 {
                self.close_file(i);
                break;
            }
            c = self.col_getc(i);
        }
        if self.skip_count && (!self.parallel_files || column_number == 0) && !single_ff {
            self.line_count += 1;
        }
    }

    /// print_white_space(): flush pending spaces as tabs+spaces.
    fn print_white_space(&mut self) {
        let mut h_old = self.output_position;
        let goal = h_old + self.spaces_not_printed;
        while goal - h_old > 1 {
            let h_new = Self::pos_after_tab(self.chars_per_output_tab, h_old);
            if h_new > goal {
                break;
            }
            pout(self.output_tab_char);
            h_old = h_new;
        }
        while {
            h_old += 1;
            h_old <= goal
        } {
            pout(b' ');
        }
        self.output_position = goal;
        self.spaces_not_printed = 0;
    }

    /// print_sep_string() — `l` and `s` persist across all pending
    /// separators (faithful to pr.c: only col_sep_length chars total are
    /// consumed per call).
    fn print_sep_string(&mut self) {
        if self.separators_not_printed <= 0 {
            if self.spaces_not_printed > 0 {
                self.print_white_space();
            }
            return;
        }
        let s = self.col_sep_string.clone();
        let mut si = 0usize;
        let mut l = self.col_sep_length;
        while self.separators_not_printed > 0 {
            self.separators_not_printed -= 1;
            while l > 0 {
                l -= 1;
                // si < s.len() guaranteed: l starts at col_sep_length == len
                let ch = s[si];
                si += 1;
                if ch == b' ' {
                    self.spaces_not_printed += 1;
                } else {
                    if self.spaces_not_printed > 0 {
                        self.print_white_space();
                    }
                    pout(ch);
                    self.output_position += 1;
                }
            }
            if self.spaces_not_printed > 0 {
                self.print_white_space();
            }
        }
    }

    /// print_clump(p, n): print/store n bytes from clump_buff.
    fn print_clump(&mut self, i: usize, n: usize) {
        for k in 0..n {
            let c = self.clump_buff[k];
            self.col_char(i, c);
        }
    }

    /// print_char(c): print with tabification of pending spaces.
    fn print_char(&mut self, c: u8) {
        if self.tabify_output {
            if c == b' ' {
                self.spaces_not_printed += 1;
                return;
            } else if self.spaces_not_printed > 0 {
                self.print_white_space();
            }
            // Nonprintables width 0 except '\b' (-1)
            // SAFETY: isprint on unsigned char value.
            let printable = unsafe { libc::isprint(c as i32) } != 0;
            if !printable {
                if c == 0x08 {
                    self.output_position -= 1;
                }
            } else {
                self.output_position += 1;
            }
        }
        pout(c);
    }

    /// skip_to_page(page) → bool
    fn skip_to_page(&mut self, page: u64) -> bool {
        let mut n = 1u64;
        while n < page {
            for _ in 1..self.lines_per_body {
                for j in 0..self.columns {
                    if self.column_vector[j].status == ColStatus::Open {
                        self.skip_read(j, j);
                    }
                }
            }
            self.last_line = true;
            for j in 0..self.columns {
                if self.column_vector[j].status == ColStatus::Open {
                    self.skip_read(j, j);
                }
            }
            if self.storing_columns {
                // FF_FOUND → ON_HOLD
                for q in self.column_vector.iter_mut() {
                    if q.status != ColStatus::Closed {
                        q.status = ColStatus::OnHold;
                    }
                }
            }
            self.reset_status();
            self.last_line = false;
            if self.files_ready_to_read < 1 {
                // error(0,0,"starting page number %"PRIuMAX" exceeds page count %"PRIuMAX)
                let mut body = b"starting page number ".to_vec();
                body.extend_from_slice(page.to_string().as_bytes());
                body.extend_from_slice(b" exceeds page count ");
                body.extend_from_slice(n.to_string().as_bytes());
                error_msg(&self.prog.clone(), 0, 0, &body);
                break;
            }
            n += 1;
        }
        self.files_ready_to_read > 0
    }

    /// char_to_clump(c): convert char to print clump; returns byte count.
    /// Fills self.clump_buff; updates input_position.
    fn char_to_clump(&mut self, c: u8) -> usize {
        let uc = c;
        let mut s: Vec<u8> = Vec::with_capacity(8);
        let width: i64;
        let mut chars: usize;
        let mut chars_per_c: i64 = 8;
        if c == self.input_tab_char {
            chars_per_c = self.chars_per_input_tab;
        }
        if c == self.input_tab_char || c == b'\t' {
            width = Self::tab_width(chars_per_c, self.input_position);
            if self.untabify_input {
                s.resize(s.len() + width as usize, b' ');
                chars = width as usize;
            } else {
                s.push(c);
                chars = 1;
            }
        } else if unsafe { libc::isprint(uc as i32) } == 0 {
            if self.use_esc_sequence {
                width = 4;
                chars = 4;
                s.push(b'\\');
                s.extend_from_slice(format!("{:03o}", uc).as_bytes());
            } else if self.use_cntrl_prefix {
                if uc < 0o200 {
                    width = 2;
                    chars = 2;
                    s.push(b'^');
                    s.push(c ^ 0o100);
                } else {
                    width = 4;
                    chars = 4;
                    s.push(b'\\');
                    s.extend_from_slice(format!("{:03o}", uc).as_bytes());
                }
            } else if c == 0x08 {
                width = -1;
                chars = 1;
                s.push(c);
            } else {
                width = 0;
                chars = 1;
                s.push(c);
            }
        } else {
            width = 1;
            chars = 1;
            s.push(c);
        }
        // backspace floor at position 0
        if width < 0 && self.input_position == 0 {
            chars = 0;
            self.input_position = 0;
        } else if width < 0 && self.input_position <= -width {
            self.input_position = 0;
        } else {
            self.input_position += width;
        }
        for (k, &b) in s.iter().enumerate() {
            if k < self.clump_buff.len() {
                self.clump_buff[k] = b;
            }
        }
        chars
    }

    /// read_line(p) → bool (false = truncated, read rest of line)
    fn read_line(&mut self, i: usize) -> bool {
        let mut c = self.col_getc(i);
        let last_input_position = self.input_position;

        if c == 0x0c && self.column_vector[i].full_page_printed {
            c = self.col_getc(i);
            if c == b'\n' as i32 {
                c = self.col_getc(i);
            }
        }
        self.column_vector[i].full_page_printed = false;

        let mut chars = 0usize;
        match c {
            0x0c => {
                let c2 = self.col_getc(i);
                if c2 != b'\n' as i32 {
                    self.col_ungetc(i, c2);
                }
                self.ff_only = true;
                if self.print_a_header && !self.storing_columns {
                    self.pad_vertically = true;
                    self.print_header();
                } else if self.keep_ff {
                    self.print_a_ff = true;
                }
                self.hold_file(i);
                return true;
            }
            -1 => {
                self.close_file(i);
                return true;
            }
            x if x == b'\n' as i32 => {}
            _ => {
                chars = self.char_to_clump(c as u8);
            }
        }

        if self.truncate_lines && self.input_position > self.chars_per_column {
            self.input_position = last_input_position;
            return false;
        }

        if self.column_vector[i].char_func != CFn::StoreChar {
            self.pad_vertically = true;
            if self.print_a_header && !self.storing_columns {
                self.print_header();
            }
            if self.parallel_files && self.align_empty_cols {
                // align empty columns at line start
                let k = self.separators_not_printed;
                self.separators_not_printed = 0;
                for j in 0..k as usize {
                    self.align_column(j);
                    self.separators_not_printed += 1;
                }
                self.padding_not_printed = self.column_vector[i].start_position;
                if self.truncate_lines {
                    self.spaces_not_printed = self.chars_per_column;
                } else {
                    self.spaces_not_printed = 0;
                }
                self.align_empty_cols = false;
            }
            if self.col_sep_length < self.padding_not_printed {
                self.pad_across_to(self.padding_not_printed - self.col_sep_length);
                self.padding_not_printed = 0;
            }
            if self.use_col_separator {
                self.print_sep_string();
            }
        }

        if self.column_vector[i].numbered {
            self.add_line_number(i);
        }
        self.empty_line = false;
        if c == b'\n' as i32 {
            return true;
        }
        self.print_clump(i, chars);

        loop {
            c = self.col_getc(i);
            match c {
                x if x == b'\n' as i32 => return true,
                0x0c => {
                    let c2 = self.col_getc(i);
                    if c2 != b'\n' as i32 {
                        self.col_ungetc(i, c2);
                    }
                    if self.keep_ff {
                        self.print_a_ff = true;
                    }
                    self.hold_file(i);
                    return true;
                }
                -1 => {
                    self.close_file(i);
                    return true;
                }
                _ => {}
            }
            let lip = self.input_position;
            chars = self.char_to_clump(c as u8);
            if self.truncate_lines && self.input_position > self.chars_per_column {
                self.input_position = lip;
                return false;
            }
            self.print_clump(i, chars);
        }
    }

    /// print_stored(p) → bool (always true)
    fn print_stored(&mut self, i: usize) -> bool {
        let line = self.column_vector[i].current_line;
        self.column_vector[i].current_line += 1;
        let first = self.line_vector[line as usize];
        let last = self.line_vector[line as usize + 1];

        self.pad_vertically = true;
        if self.print_a_header {
            self.print_header();
        }
        if self.column_vector[i].status == ColStatus::FfFound {
            for q in self.column_vector.iter_mut() {
                q.status = ColStatus::OnHold;
            }
            if self.column_vector[0].lines_to_print <= 0 {
                if !self.extremities {
                    self.pad_vertically = false;
                }
                return true; // print a header only
            }
        }
        if self.col_sep_length < self.padding_not_printed {
            self.pad_across_to(self.padding_not_printed - self.col_sep_length);
            self.padding_not_printed = 0;
        }
        if self.use_col_separator {
            self.print_sep_string();
        }
        let mut pos = first;
        while pos != last {
            let c = self.buff[pos as usize];
            self.print_char(c);
            pos += 1;
        }
        if self.spaces_not_printed == 0 {
            self.output_position =
                self.column_vector[i].start_position + self.end_vector[line as usize];
            if self.column_vector[i].start_position - self.col_sep_length == self.chars_per_margin {
                self.output_position -= self.col_sep_length;
            }
        }
        true
    }

    /// print_header()
    fn print_header(&mut self) {
        if self.page_number == 0 {
            error_msg(&self.prog.clone(), 1, 0, b"page number overflow");
        }
        self.output_position = 0;
        self.pad_across_to(self.chars_per_margin);
        self.print_white_space();

        let page_text = format!("Page {}", self.page_number).into_bytes();
        let mut available_width = self.header_width_available - Self::mbswidth(&page_text);
        available_width = available_width.max(0);
        let lhs_spaces = available_width >> 1;
        let rhs_spaces = available_width - lhs_spaces;

        // printf("\n\n%*s%s%*s%s%*s%s\n\n\n", margin,"",date,lhs," ",file,rhs," ",page)
        let mut out = Vec::new();
        out.extend_from_slice(b"\n\n");
        out.resize(out.len() + self.chars_per_margin.max(0) as usize, b' ');
        out.extend_from_slice(&self.date_text);
        out.resize(out.len() + lhs_spaces.max(1) as usize, b' ');
        out.extend_from_slice(&self.file_text);
        out.resize(out.len() + rhs_spaces.max(1) as usize, b' ');
        out.extend_from_slice(&page_text);
        out.extend_from_slice(b"\n\n\n");
        pouts(&out);

        self.print_a_header = false;
        self.output_position = 0;
    }
}

// ==================================================================
// Option tables, usage, version, main driver
// ==================================================================

const LONGOPTS: &[LongOpt] = &[
    // order MUST match GNU long_options[] for xstrtol_fatal oi lookups
    LongOpt {
        name: b"pages",
        has_arg: 1,
        val: OPT_PAGES,
    },
    LongOpt {
        name: b"columns",
        has_arg: 1,
        val: OPT_COLUMNS,
    },
    LongOpt {
        name: b"across",
        has_arg: 0,
        val: b'a' as i32,
    },
    LongOpt {
        name: b"show-control-chars",
        has_arg: 0,
        val: b'c' as i32,
    },
    LongOpt {
        name: b"double-space",
        has_arg: 0,
        val: b'd' as i32,
    },
    LongOpt {
        name: b"date-format",
        has_arg: 1,
        val: b'D' as i32,
    },
    LongOpt {
        name: b"expand-tabs",
        has_arg: 2,
        val: b'e' as i32,
    },
    LongOpt {
        name: b"form-feed",
        has_arg: 0,
        val: b'f' as i32,
    },
    LongOpt {
        name: b"header",
        has_arg: 1,
        val: b'h' as i32,
    },
    LongOpt {
        name: b"output-tabs",
        has_arg: 2,
        val: b'i' as i32,
    },
    LongOpt {
        name: b"join-lines",
        has_arg: 0,
        val: b'J' as i32,
    },
    LongOpt {
        name: b"length",
        has_arg: 1,
        val: b'l' as i32,
    },
    LongOpt {
        name: b"merge",
        has_arg: 0,
        val: b'm' as i32,
    },
    LongOpt {
        name: b"number-lines",
        has_arg: 2,
        val: b'n' as i32,
    },
    LongOpt {
        name: b"first-line-number",
        has_arg: 1,
        val: b'N' as i32,
    },
    LongOpt {
        name: b"indent",
        has_arg: 1,
        val: b'o' as i32,
    },
    LongOpt {
        name: b"no-file-warnings",
        has_arg: 0,
        val: b'r' as i32,
    },
    LongOpt {
        name: b"separator",
        has_arg: 2,
        val: b's' as i32,
    },
    LongOpt {
        name: b"sep-string",
        has_arg: 2,
        val: b'S' as i32,
    },
    LongOpt {
        name: b"omit-header",
        has_arg: 0,
        val: b't' as i32,
    },
    LongOpt {
        name: b"omit-pagination",
        has_arg: 0,
        val: b'T' as i32,
    },
    LongOpt {
        name: b"show-nonprinting",
        has_arg: 0,
        val: b'v' as i32,
    },
    LongOpt {
        name: b"width",
        has_arg: 1,
        val: b'w' as i32,
    },
    LongOpt {
        name: b"page-width",
        has_arg: 1,
        val: b'W' as i32,
    },
    LongOpt {
        name: b"help",
        has_arg: 0,
        val: GETOPT_HELP_CHAR,
    },
    LongOpt {
        name: b"version",
        has_arg: 0,
        val: GETOPT_VERSION_CHAR,
    },
];

const SHORT_OPTIONS: &[u8] = b"-0123456789D:FJN:S::TW:abcde::fh:i::l:mn::o:rs::tvw:";

fn usage_fail(prog: &[u8]) -> ! {
    let mut m = b"Try '".to_vec();
    m.extend_from_slice(prog);
    m.extend_from_slice(b" --help' for more information.\n");
    stderr_write(&m);
    xexit(1);
}

fn emit_ancillary_info_pr() {
    out_write_all(b"\nGNU coreutils online help: <https://www.gnu.org/software/coreutils/>\n");
    // translation-bugs line only for non-English locales
    if !lc_messages_is_en() {
        out_write_all(b"Report any translation bugs to <https://translationproject.org/team/>\n");
    }
    out_write_all(b"Full documentation <https://www.gnu.org/software/coreutils/pr>\nor available locally via: info '(coreutils) pr invocation'\n");
}

const HELP_PR: &[u8] = b"Usage: %s [OPTION]... [FILE]...\nPaginate or columnate FILE(s) for printing.\n\nWith no FILE, or when FILE is -, read standard input.\n\nMandatory arguments to long options are mandatory for short options too.\n  +FIRST_PAGE[:LAST_PAGE], --pages=FIRST_PAGE[:LAST_PAGE]\n                    begin [stop] printing with page FIRST_[LAST_]PAGE\n  -COLUMN, --columns=COLUMN\n                    output COLUMN columns and print columns down,\n                    unless -a is used. Balance number of lines in the\n                    columns on each page\n  -a, --across      print columns across rather than down, used together\n                    with -COLUMN\n  -c, --show-control-chars\n                    use hat notation (^G) and octal backslash notation\n  -d, --double-space\n                    double space the output\n  -D, --date-format=FORMAT\n                    use FORMAT for the header date\n  -e[CHAR[WIDTH]], --expand-tabs[=CHAR[WIDTH]]\n                    expand input CHARs (TABs) to tab WIDTH (8)\n  -F, -f, --form-feed\n                    use form feeds instead of newlines to separate pages\n                    (by a 3-line page header with -F or a 5-line header\n                    and trailer without -F)\n  -h, --header=HEADER\n                    use a centered HEADER instead of filename in page header,\n                    -h \"\" prints a blank line, don't use -h\"\"\n  -i[CHAR[WIDTH]], --output-tabs[=CHAR[WIDTH]]\n                    replace spaces with CHARs (TABs) to tab WIDTH (8)\n  -J, --join-lines  merge full lines, turns off -W line truncation, no column\n                    alignment, --sep-string[=STRING] sets separators\n  -l, --length=PAGE_LENGTH\n                    set the page length to PAGE_LENGTH (66) lines\n                    (default number of lines of text 56, and with -F 63).\n                    implies -t if PAGE_LENGTH <= 10\n  -m, --merge       print all files in parallel, one in each column,\n                    truncate lines, but join lines of full length with -J\n  -n[SEP[DIGITS]], --number-lines[=SEP[DIGITS]]\n                    number lines, use DIGITS (5) digits, then SEP (TAB),\n                    default counting starts with 1st line of input file\n  -N, --first-line-number=NUMBER\n                    start counting with NUMBER at 1st line of first\n                    page printed (see +FIRST_PAGE)\n  -o, --indent=MARGIN\n                    offset each line with MARGIN (zero) spaces, do not\n                    affect -w or -W, MARGIN will be added to PAGE_WIDTH\n  -r, --no-file-warnings\n                    omit warning when a file cannot be opened\n  -s[CHAR], --separator[=CHAR]\n                    separate columns by a single character, default for CHAR\n                    is the <TAB> character without -w and 'no char' with -w.\n                    -s[CHAR] turns off line truncation of all 3 column\n                    options (-COLUMN|-a -COLUMN|-m) except -w is set\n  -S[STRING], --sep-string[=STRING]\n                    separate columns by STRING,\n                    without -S: Default separator <TAB> with -J and <space>\n                    otherwise (same as -S\" \"), no effect on column options\n  -t, --omit-header  omit page headers and trailers;\n                     implied if PAGE_LENGTH <= 10\n  -T, --omit-pagination\n                    omit page headers and trailers, eliminate any pagination\n                    by form feeds set in input files\n  -v, --show-nonprinting\n                    use octal backslash notation\n  -w, --width=PAGE_WIDTH\n                    set page width to PAGE_WIDTH (72) characters for\n                    multiple text-column output only, -s[char] turns off (72)\n  -W, --page-width=PAGE_WIDTH\n                    set page width to PAGE_WIDTH (72) characters always,\n                    truncate lines, except -J option is set, no interference\n                    with -S or -s\n      --help        display this help and exit\n      --version     output version information and exit\n";

const VERSION_PR: &[u8] = b"pr (GNU coreutils) 9.4\nCopyright (C) 2023 Free Software Foundation, Inc.\nLicense GPLv3+: GNU GPL version 3 or later <https://gnu.org/licenses/gpl.html>.\nThis is free software: you are free to change and redistribute it.\nThere is NO WARRANTY, to the extent permitted by law.\n\nWritten by Pete TerMaat and Roland Huebner.\n";

/// usage(status): EXIT_SUCCESS → help text; else Try-help + exit(status).
fn usage(status: i32, prog: &[u8]) -> ! {
    if status != 0 {
        // emit_try_help uses argv[0] verbatim
        let mut m = b"Try '".to_vec();
        m.extend_from_slice(prog);
        m.extend_from_slice(b" --help' for more information.\n");
        stderr_write(&m);
        xexit(status);
    }
    // substitute %s with argv[0]
    let mut hm = Vec::new();
    let mut idx = 0usize;
    while idx < HELP_PR.len() {
        if HELP_PR[idx] == b'%' && idx + 1 < HELP_PR.len() && HELP_PR[idx + 1] == b's' {
            hm.extend_from_slice(prog);
            idx += 2;
        } else {
            hm.push(HELP_PR[idx]);
            idx += 1;
        }
    }
    out_write_all(&hm);
    emit_ancillary_info_pr();
    flush_stdout();
    xexit(0);
}

/// posixly_correct(): POSIXLY_CORRECT env is set (nonempty).
fn posixly_correct() -> bool {
    std::env::var_os("POSIXLY_CORRECT").is_some()
}

/// hard_locale(LC_TIME): false for "C"/"POSIX" locale names.
fn hard_locale_time() -> bool {
    // SAFETY: setlocale(LC_TIME, NULL) returns a static string.
    unsafe {
        let p = libc::setlocale(libc::LC_TIME, std::ptr::null());
        if p.is_null() {
            return false;
        }
        let s = std::ffi::CStr::from_ptr(p).to_bytes();
        !(s == b"C" || s == b"POSIX")
    }
}

/// GNU main(): full option scan + print dispatch. Never returns.
pub fn pr_run(_prog: &[u8], argv0: &[u8], args: &[Vec<u8>]) -> ! {
    // initialize_main + setlocale(LC_ALL, "")
    // SAFETY: setlocale with "" reads the environment; always safe.
    unsafe {
        libc::setlocale(libc::LC_ALL, c"".as_ptr());
    }
    let argv0v = argv0.to_vec();
    let mut pr = Pr::new(argv0v.clone());

    let mut n_files = 0usize;
    let mut file_names: Vec<Vec<u8>> = Vec::with_capacity(args.len());
    let mut old_options = false;
    let mut old_w = false;
    let mut old_s = false;
    let mut column_count_string: Vec<u8> = Vec::new();
    let mut n_digits = 0usize;

    let mut g = GOpt::new(args, posixly_correct(), LONGOPTS, SHORT_OPTIONS);
    loop {
        let o = match g.step(args, &argv0v) {
            Err(()) => usage(1, &argv0v),
            Ok(GStep::Done) => break,
            Ok(GStep::Opt(o)) => o,
        };
        let c = o.c;
        if (b'0' as i32..=b'9' as i32).contains(&c) {
            column_count_string.truncate(n_digits);
            column_count_string.push(c as u8);
            n_digits += 1;
            continue;
        }
        n_digits = 0;

        match c {
            1 => {
                // Non-option argument (RETURN_IN_ORDER).
                let arg = o.optarg.clone().unwrap_or_default();
                // long option --page dominates old '+FIRST_PAGE ...'.
                let is_page = pr.first_page_number == 0
                    && arg.first() == Some(&b'+')
                    && first_last_page(&pr, -2, b'+' as i32, &arg[1..])
                        .map(|(f, l)| {
                            pr.first_page_number = f;
                            pr.last_page_number = l;
                            true
                        })
                        .unwrap_or(false);
                if !is_page {
                    file_names.push(arg);
                    n_files += 1;
                }
            }
            OPT_PAGES => {
                let arg = o.optarg.clone().unwrap_or_default();
                if o.optarg.is_none() {
                    error_msg(
                        &argv0v,
                        1,
                        0,
                        b"'--pages=FIRST_PAGE[:LAST_PAGE]' missing argument",
                    );
                }
                match first_last_page(&pr, o.oi, 0, &arg) {
                    Some((f, l)) => {
                        pr.first_page_number = f;
                        pr.last_page_number = l;
                    }
                    None => {
                        let mut body = b"invalid page range ".to_vec();
                        body.extend_from_slice(&quote_locale(&arg));
                        error_msg(&argv0v, 1, 0, &body);
                    }
                }
            }
            OPT_COLUMNS => {
                let arg = o.optarg.clone().unwrap_or_default();
                pr.columns = xdectoimax(&argv0v, &arg, 1, b"invalid number of columns") as usize;
                pr.explicit_columns = true;
                column_count_string.clear();
                n_digits = 0;
            }
            GETOPT_HELP_CHAR => usage(0, &argv0v),
            GETOPT_VERSION_CHAR => {
                out_write_all(VERSION_PR);
                flush_stdout();
                xexit(0);
            }
            _ => match c as u8 {
                b'a' => {
                    pr.print_across_flag = true;
                    pr.storing_columns = false;
                }
                b'b' => pr.balance_columns = true,
                b'c' => pr.use_cntrl_prefix = true,
                b'd' => pr.double_space = true,
                b'D' => pr.date_format = o.optarg.clone().unwrap_or_default(),
                b'e' => {
                    if let Some(a) = &o.optarg {
                        getoptarg(
                            &argv0v,
                            a,
                            b'e',
                            &mut pr.input_tab_char,
                            &mut pr.chars_per_input_tab,
                        );
                    }
                    pr.untabify_input = true;
                }
                b'f' | b'F' => pr.use_form_feed = true,
                b'h' => pr.custom_header = o.optarg.clone(),
                b'i' => {
                    if let Some(a) = &o.optarg {
                        getoptarg(
                            &argv0v,
                            a,
                            b'i',
                            &mut pr.output_tab_char,
                            &mut pr.chars_per_output_tab,
                        );
                    }
                    pr.tabify_output = true;
                }
                b'J' => pr.join_lines = true,
                b'l' => {
                    let a = o.optarg.clone().unwrap_or_default();
                    pr.lines_per_page =
                        xdectoimax(&argv0v, &a, 1, b"'-l PAGE_LENGTH' invalid number of lines");
                }
                b'm' => {
                    pr.parallel_files = true;
                    pr.storing_columns = false;
                }
                b'n' => {
                    pr.numbered_lines = true;
                    if let Some(a) = &o.optarg {
                        getoptarg(
                            &argv0v,
                            a,
                            b'n',
                            &mut pr.number_separator,
                            &mut pr.chars_per_number,
                        );
                    }
                }
                b'N' => {
                    pr.skip_count = false;
                    let a = o.optarg.clone().unwrap_or_default();
                    pr.start_line_num = xdectoimax(
                        &argv0v,
                        &a,
                        i32::MIN as i64,
                        b"'-N NUMBER' invalid starting line number",
                    );
                }
                b'o' => {
                    let a = o.optarg.clone().unwrap_or_default();
                    pr.chars_per_margin =
                        xdectoimax(&argv0v, &a, 0, b"'-o MARGIN' invalid line offset");
                }
                b'r' => pr.ignore_failed_opens = true,
                b's' => {
                    old_options = true;
                    old_s = true;
                    if !pr.use_col_separator {
                        if let Some(a) = &o.optarg {
                            let (s, l) = separator_string(&argv0v, a);
                            pr.col_sep_string = s;
                            pr.col_sep_length = l;
                        }
                    }
                }
                b'S' => {
                    old_s = false;
                    pr.col_sep_string = Vec::new();
                    pr.col_sep_length = 0;
                    pr.use_col_separator = true;
                    if let Some(a) = &o.optarg {
                        let (s, l) = separator_string(&argv0v, a);
                        pr.col_sep_string = s;
                        pr.col_sep_length = l;
                    }
                }
                b't' => {
                    pr.extremities = false;
                    pr.keep_ff = true;
                }
                b'T' => {
                    pr.extremities = false;
                    pr.keep_ff = false;
                }
                b'v' => pr.use_esc_sequence = true,
                b'w' => {
                    old_options = true;
                    old_w = true;
                    let a = o.optarg.clone().unwrap_or_default();
                    let tmp = xdectoimax(
                        &argv0v,
                        &a,
                        1,
                        b"'-w PAGE_WIDTH' invalid number of characters",
                    );
                    if !pr.truncate_lines {
                        pr.chars_per_line = tmp;
                    }
                }
                b'W' => {
                    old_w = false;
                    pr.truncate_lines = true;
                    let a = o.optarg.clone().unwrap_or_default();
                    pr.chars_per_line = xdectoimax(
                        &argv0v,
                        &a,
                        1,
                        b"'-W PAGE_WIDTH' invalid number of characters",
                    );
                }
                _ => usage(1, &argv0v),
            },
        }
    }

    if !column_count_string.is_empty() {
        pr.columns = xdectoimax(
            &argv0v,
            &column_count_string,
            1,
            b"invalid number of columns",
        ) as usize;
        pr.explicit_columns = true;
    }

    if pr.date_format.is_empty() {
        pr.date_format = if posixly_correct() && !hard_locale_time() {
            b"%b %e %H:%M %Y".to_vec()
        } else {
            b"%Y-%m-%d %H:%M".to_vec()
        };
    }

    // localtz = tzalloc(getenv("TZ")) — localtime_r honors TZ env.

    if pr.first_page_number == 0 {
        pr.first_page_number = 1;
    }
    if pr.parallel_files && pr.explicit_columns {
        error_msg(
            &argv0v,
            1,
            0,
            b"cannot specify number of columns when printing in parallel",
        );
    }
    if pr.parallel_files && pr.print_across_flag {
        error_msg(
            &argv0v,
            1,
            0,
            b"cannot specify both printing across and printing in parallel",
        );
    }

    // old-option translation
    if old_options {
        if old_w {
            if pr.parallel_files || pr.explicit_columns {
                pr.truncate_lines = true;
                if old_s {
                    pr.use_col_separator = true;
                }
            } else {
                pr.join_lines = true;
            }
        } else if !pr.use_col_separator && old_s && (pr.parallel_files || pr.explicit_columns) {
            if !pr.truncate_lines {
                pr.join_lines = true;
                if pr.col_sep_length > 0 {
                    pr.use_col_separator = true;
                }
            } else {
                pr.use_col_separator = true;
            }
        }
    }

    // remaining operands after "--"
    for a in g.operands(args) {
        file_names.push(a.to_vec());
        n_files += 1;
    }

    if n_files == 0 {
        pr.print_files(0, &[]);
    } else if pr.parallel_files {
        pr.print_files(n_files as i64, &file_names);
    } else {
        for i in 0..n_files {
            pr.print_files(1, &file_names[i..i + 1]);
        }
    }

    // cleanup() — Rust drops; then fclose(stdin) check omitted
    // (error indicator cleared by close_file/clearerr).
    flush_stdout();
    xexit(if pr.failed_opens { 1 } else { 0 });
}
