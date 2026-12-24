//! Name order as File Explorer has it (#331): Windows' sort keys for the user's language, with
//! numbers compared as numbers and case ignored. Arke's own order (`sort::natural_cmp`) compared
//! everything that isn't ASCII by code point, so names in Japanese, Chinese and other scripts came
//! out in a different order than in File Explorer, most of all with Japanese as the system
//! language.
//!
//! A sort key is bytes that compare the way the names do (`LCMapStringEx` with `LCMAP_SORTKEY`).
//! Comparing two names through Windows on every comparison is five times slower than Arke's order;
//! a key made once per name and compared as bytes makes sorting faster than before. The keys live
//! only in memory, next to the entry ([`crate::entry::Entry::collation`]); they are never written
//! to disk, since Windows updates can change them. A folder's listing makes them on its own
//! thread, spread over the cores for big folders ([`prepare`]); other lists make them when they
//! are sorted by name.
//!
//! Where Windows can't make keys (other systems, or the call fails) the order is
//! `sort::natural_cmp`, as before.

use std::sync::{Arc, OnceLock};

use crate::entry::Entry;

/// Below this many entries keys are made on the calling thread.
const PARALLEL_FROM: usize = 512;

/// Whether names are ordered by Windows' sort keys; checked once.
pub fn available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| imp::key("a10").is_some())
}

/// The sort key for `name`. A name Windows can't make a key for (which a valid name shouldn't
/// be) gets one that sorts after every real key, in natural order among themselves, so the order
/// stays total.
pub(crate) fn key(name: &str) -> Arc<[u8]> {
    imp::key(name).unwrap_or_else(|| {
        let mut out = vec![0xFF, 0xFF];
        out.extend_from_slice(name.to_lowercase().as_bytes());
        out.into()
    })
}

/// The sort key for `name` in language `locale` (`zh-CN`), for tests that need one language's
/// order whatever the machine's is.
#[cfg(all(test, windows))]
pub(crate) fn key_for(locale: &str, name: &str) -> Option<Arc<[u8]>> {
    imp::key_for(locale, name)
}

/// Makes the keys `entries` don't have yet; on several threads for big lists. Does nothing where
/// names aren't ordered by keys.
pub fn prepare(entries: &[Entry]) {
    if !available() {
        return;
    }
    let threads = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
    if entries.len() < PARALLEL_FROM || threads < 2 {
        for entry in entries {
            entry.collation();
        }
        return;
    }
    let chunk = entries.len().div_ceil(threads.min(8));
    std::thread::scope(|scope| {
        for part in entries.chunks(chunk) {
            scope.spawn(move || {
                for entry in part {
                    entry.collation();
                }
            });
        }
    });
}

#[cfg(windows)]
mod imp {
    use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, GetLastError, LPARAM};
    use windows::Win32::Globalization::{
        LCMAP_SORTKEY, LCMapStringEx, NORM_IGNORECASE, SORT_DIGITSASNUMBERS,
    };
    use windows::core::PCWSTR;

    /// What File Explorer's `StrCmpLogicalW` does: case ignored, digits as numbers.
    const FLAGS: u32 = LCMAP_SORTKEY | NORM_IGNORECASE.0 | SORT_DIGITSASNUMBERS.0;
    /// 常规文件名 UTF-16 栈缓冲上限，避免每次生成排序键都堆分配。
    const STACK_NAME_UNITS: usize = 256;
    /// 排序键栈缓冲（按 u16 切片长度 512 传入即 512 字节容量，覆盖绝大多数文件名）。
    const STACK_KEY_UNITS: usize = 512;

    pub(super) fn key(name: &str) -> Option<std::sync::Arc<[u8]>> {
        key_in(PCWSTR::null(), name)
    }

    /// The key in the given language; tests pin one.
    #[cfg(test)]
    pub(super) fn key_for(locale: &str, name: &str) -> Option<std::sync::Arc<[u8]>> {
        let locale: Vec<u16> = locale.encode_utf16().chain([0]).collect();
        key_in(PCWSTR(locale.as_ptr()), name)
    }

    fn key_in(locale: PCWSTR, name: &str) -> Option<std::sync::Arc<[u8]>> {
        if name.is_empty() {
            return Some(std::sync::Arc::from(&[][..]));
        }
        // 短文件名在栈上编码 UTF-16，超长时才退回 Vec。
        let mut wide_stack = [0u16; STACK_NAME_UNITS];
        let mut wide_len = 0usize;
        let mut wide_heap = Vec::new();
        for unit in name.encode_utf16() {
            if wide_heap.is_empty() && wide_len < wide_stack.len() {
                wide_stack[wide_len] = unit;
                wide_len += 1;
            } else {
                if wide_heap.is_empty() {
                    wide_heap.reserve(STACK_NAME_UNITS * 2);
                    wide_heap.extend_from_slice(&wide_stack[..wide_len]);
                }
                wide_heap.push(unit);
            }
        }
        let wide: &[u16] = if wide_heap.is_empty() {
            &wide_stack[..wide_len]
        } else {
            &wide_heap
        };

        // 优先用栈缓冲一次调用 LCMapStringEx 完成转换，省去长度探测调用与堆分配。
        let mut out_stack = [0u16; STACK_KEY_UNITS];
        // SAFETY: LCMAP_SORTKEY 以字节计数写入，out_stack.len() 字节远小于其 2*len 实际字节空间。
        let got = unsafe {
            LCMapStringEx(
                locale,
                FLAGS,
                wide,
                Some(&mut out_stack[..]),
                None,
                None,
                LPARAM(0),
            )
        };
        if let Some(got) = usize::try_from(got).ok().filter(|&n| n > 0) {
            // SAFETY: LCMapStringEx 在 out_stack 起始处写入了 got 字节。
            let bytes = unsafe { std::slice::from_raw_parts(out_stack.as_ptr().cast::<u8>(), got) };
            return Some(std::sync::Arc::from(bytes));
        }
        // SAFETY: 读取紧邻 LCMapStringEx 的线程错误码。
        if unsafe { GetLastError() } != ERROR_INSUFFICIENT_BUFFER {
            return None;
        }

        // 超长排序键回退到两段式（先探测长度，再精确分配）。
        // SAFETY: 仅查询所需字节数，无输出缓冲。
        let need = unsafe { LCMapStringEx(locale, FLAGS, wide, None, None, None, LPARAM(0)) };
        let need = usize::try_from(need).ok().filter(|&n| n > 0)?;
        let mut buf = vec![0u16; need];
        // SAFETY: 最多写入 need 字节，buf 实际空间为 2 * need 字节。
        let got = unsafe {
            LCMapStringEx(
                locale,
                FLAGS,
                wide,
                Some(&mut buf[..]),
                None,
                None,
                LPARAM(0),
            )
        };
        let got = usize::try_from(got).ok().filter(|&n| n > 0)?;
        // SAFETY: LCMapStringEx 在 buf 起始处写入了 got 字节。
        let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), got) };
        Some(std::sync::Arc::from(bytes))
    }
}

#[cfg(not(windows))]
mod imp {
    pub(super) const fn key(_: &str) -> Option<std::sync::Arc<[u8]>> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::EntryKind;
    use crate::sort::{SortColumn, SortSpec};

    fn file(name: &str) -> Entry {
        Entry::new(name, EntryKind::File, 0, None, 0)
    }

    fn sorted(names: &[&str]) -> Vec<String> {
        let mut v: Vec<Entry> = names.iter().map(|n| file(n)).collect();
        SortSpec::by(SortColumn::Name, true, false).sort(&mut v);
        v.iter().map(|e| e.name.to_string()).collect()
    }

    /// Arke's name order is File Explorer's: `StrCmpLogicalW`, in the user's language, for names
    /// in several scripts, with numbers, symbols, case and full-width forms (#331).
    #[cfg(windows)]
    #[test]
    fn names_sort_as_file_explorer_sorts_them() {
        use windows::Win32::UI::Shell::StrCmpLogicalW;
        use windows::core::PCWSTR;
        let names = [
            "写真10.jpg",
            "写真2.jpg",
            "ファイル",
            "ふぁいる",
            "ﾌｧｲﾙ",
            "日本語",
            "東京",
            "资料",
            "資料",
            "報告",
            "会議記録",
            "Éclair",
            "eclair",
            "über",
            "Zebra",
            "zebra",
            "_notes",
            "01 notes",
            "#tag8",
            "#tag008",
            "file10",
            "file2",
            "File1",
            "(1) copy",
            "-dash",
            "~tilde",
            "[x]",
            "ａｂｃ",
            "abc",
            "１２",
            "12",
            "αβγ",
            "Ωmega",
            "кириллица",
            "한국어",
            "a b",
            "a_b",
            "a-b",
        ];
        let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
        let mut expected: Vec<&str> = names.to_vec();
        expected.sort_by(|a, b| {
            let (wa, wb) = (wide(a), wide(b));
            // SAFETY: NUL-terminated strings that live through the call.
            let r = unsafe { StrCmpLogicalW(PCWSTR(wa.as_ptr()), PCWSTR(wb.as_ptr())) };
            r.cmp(&0).then_with(|| a.cmp(b))
        });
        assert!(available());
        assert_eq!(sorted(&names), expected);
    }

    #[test]
    fn numbers_compare_as_numbers() {
        assert_eq!(
            sorted(&["file10", "file2", "file1"]),
            ["file1", "file2", "file10"]
        );
    }

    /// A name without a Windows key goes after every real one, in a total order.
    #[test]
    fn names_without_a_key_go_last() {
        let mut keys = [key("b"), key("a")];
        keys.sort();
        let lost: Arc<[u8]> = {
            let mut out = vec![0xFF, 0xFF];
            out.extend_from_slice(b"a");
            out.into()
        };
        assert!(keys.iter().all(|k| *k < lost));
    }

    #[test]
    fn big_lists_get_every_key_on_several_threads() {
        let entries: Vec<Entry> = (0..PARALLEL_FROM * 3)
            .map(|i| file(&format!("f{i}")))
            .collect();
        prepare(&entries);
        if available() {
            assert!(entries.iter().all(|e| e.collation.get().is_some()));
        }
    }

    /// Rows of an expanded folder are ordered by their own path, not by the child's name alone.
    #[test]
    fn a_nested_row_gets_a_key_for_its_own_name() {
        let parent = Entry::new("b", EntryKind::Dir, 0, None, 0);
        let child = file("a");
        let _ = child.collation();
        let row = crate::tree::nested(&parent, &child);
        assert_eq!(row.collation(), &*key(&row.name));
    }
}
