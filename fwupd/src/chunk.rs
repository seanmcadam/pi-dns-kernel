//! Accept or reject one firmware upload chunk.
//!
//! The kernel still copies the user pointer, holds the job mutex, writes
//! FAT, and pets the watchdog. This module only decides start, write,
//! skip, or a negative errno-style code. Check order matches the old
//! `kernel/src/fw.rs` `chunk` path, including which error wins when
//! several checks fail.

/// Test upload (`FWTEST.BIN`). A kernel image uses [`KIND_KERNEL`].
pub const KIND_TEST: u8 = 1;
/// Kernel image upload.
pub const KIND_KERNEL: u8 = 2;

/// Raw chunk ceiling. Matches the kernel 16 KiB buffer.
pub const CHUNK_MAX: u64 = 16 * 1024;
/// Maximum `FWTEST.BIN` size.
pub const TEST_MAX: u32 = 64 * 1024;
/// Maximum kernel image size.
pub const KERNEL_MAX: u32 = 8 * 1024 * 1024;

/// Job fields the chunk decision reads.
///
/// `receiving` is true only while the job is still accepting bytes.
/// Verify, staging, and staged skip a retry whose kind and total match.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JobView {
    pub kind: u8,
    pub total: u32,
    pub got: u32,
    pub receiving: bool,
}

/// What the kernel does with a chunk that passed [`chunk_gate`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChunkStep {
    /// `offset == 0`. Start a new transfer, then write these bytes.
    Start,
    /// Append at the current progress.
    Write,
    /// Duplicate, finished-phase retry, or last-chunk retry after staging.
    Skip,
}

/// Map a firmware syscall kind to the upload kind. `1` is the test file
/// and `2` is the kernel image. Any other value is rejected.
pub fn upload_kind(kind: u64) -> Option<u8> {
    match kind {
        1 => Some(KIND_TEST),
        2 => Some(KIND_KERNEL),
        _ => None,
    }
}

/// Kind, length, 32-bit width, and image-size limits.
///
/// These run before the kernel copies the user pointer, so `-4` and
/// `-11` still beat a later `copy_in` failure (`-2`). `-4` is a bad
/// kind, length, or width. `-11` is an empty or oversized total.
pub fn chunk_limits(kind: u64, offset: u64, total: u64, len: u64) -> Result<u8, i64> {
    let Some(kind) = upload_kind(kind) else {
        return Err(-4);
    };
    if len == 0 || len > CHUNK_MAX || offset > u32::MAX as u64 || total > u32::MAX as u64 {
        return Err(-4);
    }
    let max = if kind == KIND_TEST {
        TEST_MAX
    } else {
        KERNEL_MAX
    };
    if total == 0 || total > u64::from(max) {
        return Err(-11);
    }
    Ok(kind)
}

/// Decide start, write, skip, or reject for one chunk.
///
/// Check order, unchanged from the kernel:
/// 1. kind not 1 or 2 → `-4`
/// 2. `len == 0`, `len > 16 KiB`, `offset > u32::MAX`, or `total > u32::MAX` → `-4`
/// 3. `total == 0` or total above the kind max → `-11`
/// 4. `offset == 0` → [`ChunkStep::Start`] (a new job replaces any current job)
/// 5. matching job not receiving → [`ChunkStep::Skip`]
/// 6. matching receiving job and `offset == got` → [`ChunkStep::Write`]
/// 7. matching receiving job, `offset < got`, and `offset + len == got` → [`ChunkStep::Skip`]
/// 8. no job, `offset != 0`, `offset + len == total`, and `dest_len == total` → [`ChunkStep::Skip`]
/// 9. otherwise → `-10`
///
/// `offset + len` uses `u32` saturating add, same as the kernel. A write
/// whose end is past `total` is still [`ChunkStep::Write`];
/// [`crate::Transfer::accept`] rejects it after the bytes are written.
pub fn chunk_gate(
    kind: u64,
    offset: u64,
    total: u64,
    len: u64,
    job: Option<JobView>,
    dest_len: u32,
) -> Result<ChunkStep, i64> {
    let kind = chunk_limits(kind, offset, total, len)?;
    let offset = offset as u32;
    let total = total as u32;
    let len_n = len as u32;
    if offset == 0 {
        return Ok(ChunkStep::Start);
    }
    match job {
        Some(job) if job.kind == kind && job.total == total && !job.receiving => {
            Ok(ChunkStep::Skip)
        }
        Some(job)
            if job.kind == kind && job.receiving && job.total == total && job.got == offset =>
        {
            Ok(ChunkStep::Write)
        }
        Some(job)
            if job.kind == kind
                && job.receiving
                && job.total == total
                && offset < job.got
                && offset.saturating_add(len_n) == job.got =>
        {
            Ok(ChunkStep::Skip)
        }
        // The job is gone because the rename already finished. A retry of
        // the last chunk must not look like a fresh gap, and it must not
        // append the bytes again. `finish` reports the staged state.
        None if offset != 0 && offset.saturating_add(len_n) == total && dest_len == total => {
            Ok(ChunkStep::Skip)
        }
        _ => Err(-10),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recv(kind: u8, total: u32, got: u32) -> JobView {
        JobView {
            kind,
            total,
            got,
            receiving: true,
        }
    }

    fn done(kind: u8, total: u32, got: u32) -> JobView {
        JobView {
            kind,
            total,
            got,
            receiving: false,
        }
    }

    #[test]
    fn limits_map_kind_and_keep_check_order() {
        assert_eq!(upload_kind(1), Some(KIND_TEST));
        assert_eq!(upload_kind(2), Some(KIND_KERNEL));
        assert_eq!(upload_kind(0), None);
        assert_eq!(upload_kind(3), None);
        assert_eq!(upload_kind(u64::MAX), None);
        assert_eq!(chunk_limits(1, 0, 16, 1), Ok(KIND_TEST));
        assert_eq!(chunk_limits(2, 0, 4096, 1), Ok(KIND_KERNEL));
        assert_eq!(chunk_limits(0, 0, 16, 1), Err(-4));
        assert_eq!(chunk_limits(3, 0, 16, 1), Err(-4));
        assert_eq!(chunk_limits(u64::MAX, 0, 16, 1), Err(-4));
        // Kind is checked before length, and length before total size.
        assert_eq!(chunk_limits(0, 0, 0, 0), Err(-4));
        assert_eq!(chunk_limits(1, 0, 0, 0), Err(-4));
        assert_eq!(chunk_limits(1, 0, 0, 1), Err(-11));
        assert_eq!(chunk_limits(1, 0, 16, 0), Err(-4));
        assert_eq!(chunk_limits(1, 0, 16, CHUNK_MAX), Ok(KIND_TEST));
        assert_eq!(chunk_limits(1, 0, 16, CHUNK_MAX + 1), Err(-4));
        assert_eq!(chunk_limits(1, u64::from(u32::MAX), 16, 1), Ok(KIND_TEST));
        assert_eq!(chunk_limits(1, u64::from(u32::MAX) + 1, 16, 1), Err(-4));
        assert_eq!(chunk_limits(1, u64::MAX, 16, 1), Err(-4));
        assert_eq!(chunk_limits(1, 0, u64::from(u32::MAX), 1), Err(-11));
        assert_eq!(chunk_limits(1, 0, u64::from(u32::MAX) + 1, 1), Err(-4));
        assert_eq!(chunk_limits(1, 0, u64::MAX, 1), Err(-4));
        assert_eq!(chunk_limits(1, 0, u64::from(TEST_MAX), 1), Ok(KIND_TEST));
        assert_eq!(chunk_limits(1, 0, u64::from(TEST_MAX) + 1, 1), Err(-11));
        assert_eq!(
            chunk_limits(2, 0, u64::from(TEST_MAX) + 1, 1),
            Ok(KIND_KERNEL)
        );
        assert_eq!(
            chunk_limits(2, 0, u64::from(KERNEL_MAX), 1),
            Ok(KIND_KERNEL)
        );
        assert_eq!(chunk_limits(2, 0, u64::from(KERNEL_MAX) + 1, 1), Err(-11));
        // Width is checked before total size: oversized offset plus empty total is -4.
        assert_eq!(chunk_limits(1, u64::MAX, 0, 1), Err(-4));
        // Length is checked before total size.
        assert_eq!(chunk_limits(1, 0, u64::from(TEST_MAX) + 1, 0), Err(-4));
    }

    #[test]
    fn offset_zero_starts_even_when_a_job_is_already_open() {
        assert_eq!(chunk_gate(1, 0, 32, 8, None, 0), Ok(ChunkStep::Start));
        assert_eq!(
            chunk_gate(1, 0, 32, 8, Some(recv(1, 32, 8)), 0),
            Ok(ChunkStep::Start)
        );
        assert_eq!(
            chunk_gate(2, 0, 4096, 16, Some(recv(1, 32, 8)), 99),
            Ok(ChunkStep::Start)
        );
        assert_eq!(
            chunk_gate(1, 0, 32, 8, Some(done(1, 32, 32)), 32),
            Ok(ChunkStep::Start)
        );
    }

    #[test]
    fn sequential_write_duplicate_skip_gap_and_retry() {
        let job = Some(recv(1, 32, 8));
        assert_eq!(chunk_gate(1, 8, 32, 8, job, 0), Ok(ChunkStep::Write));
        assert_eq!(chunk_gate(1, 0, 32, 8, job, 0), Ok(ChunkStep::Start));
        assert_eq!(chunk_gate(1, 4, 32, 4, job, 0), Ok(ChunkStep::Skip));
        // Partial overlap is not a duplicate of the last accepted chunk.
        assert_eq!(chunk_gate(1, 4, 32, 8, job, 0), Err(-10));
        assert_eq!(chunk_gate(1, 4, 32, 2, job, 0), Err(-10));
        // Gap ahead of progress.
        assert_eq!(chunk_gate(1, 9, 32, 8, job, 0), Err(-10));
        // A write whose end is past total is still Write; accept fails later.
        assert_eq!(
            chunk_gate(1, 24, 32, 16, Some(recv(1, 32, 24)), 0),
            Ok(ChunkStep::Write)
        );
    }

    #[test]
    fn finished_phase_skips_any_offset_when_kind_and_total_match() {
        let job = Some(done(2, 4096, 4096));
        assert_eq!(chunk_gate(2, 16, 4096, 16, job, 0), Ok(ChunkStep::Skip));
        assert_eq!(chunk_gate(2, 1, 4096, 1, job, 0), Ok(ChunkStep::Skip));
        assert_eq!(chunk_gate(2, 4095, 4096, 1, job, 0), Ok(ChunkStep::Skip));
        assert_eq!(chunk_gate(1, 16, 4096, 16, job, 0), Err(-10));
        assert_eq!(chunk_gate(2, 16, 4095, 16, job, 0), Err(-10));
    }

    #[test]
    fn kind_or_total_mismatch_against_the_active_job_is_bad_offset() {
        let job = Some(recv(1, 32, 8));
        assert_eq!(chunk_gate(2, 8, 32, 8, job, 0), Err(-10));
        assert_eq!(chunk_gate(1, 8, 31, 8, job, 0), Err(-10));
        assert_eq!(chunk_gate(1, 8, 33, 8, job, 0), Err(-10));
    }

    #[test]
    fn last_chunk_retry_after_the_job_is_gone_uses_dest_len() {
        assert_eq!(chunk_gate(1, 24, 32, 8, None, 32), Ok(ChunkStep::Skip));
        assert_eq!(chunk_gate(1, 24, 32, 8, None, 31), Err(-10));
        assert_eq!(chunk_gate(1, 24, 32, 8, None, 0), Err(-10));
        assert_eq!(chunk_gate(1, 24, 32, 8, None, 33), Err(-10));
        // Not the last chunk.
        assert_eq!(chunk_gate(1, 16, 32, 8, None, 32), Err(-10));
        // No job and a non-zero offset that does not finish the file.
        assert_eq!(chunk_gate(2, 8, 4096, 8, None, 4096), Err(-10));
        // dest_len equal to total is not enough when the job is still open
        // and the offset is a gap.
        assert_eq!(chunk_gate(1, 16, 32, 8, Some(recv(1, 32, 8)), 32), Err(-10));
    }

    #[test]
    fn last_chunk_and_width_ok_u32_max_offset() {
        let job = Some(recv(1, 64, 64));
        // offset 60 + len 4 == got 64 → skip duplicate of the last chunk.
        assert_eq!(chunk_gate(1, 60, 64, 4, job, 0), Ok(ChunkStep::Skip));
        let end = u64::from(TEST_MAX);
        assert_eq!(
            chunk_gate(1, end - 8, end, 8, None, TEST_MAX),
            Ok(ChunkStep::Skip)
        );
        assert_eq!(
            chunk_gate(1, end - 8, end, 8, Some(recv(1, TEST_MAX, TEST_MAX)), 0),
            Ok(ChunkStep::Skip)
        );
        // offset == got == TEST_MAX is past the last byte; a receiving job
        // with got == total still Writes, matching the old kernel.
        assert_eq!(
            chunk_gate(1, end, end, 1, Some(recv(1, TEST_MAX, TEST_MAX)), 0),
            Ok(ChunkStep::Write)
        );
        // offset == u32::MAX passes the width check, but total cannot be
        // u32::MAX for either kind, so the size check returns -11.
        assert_eq!(
            chunk_gate(
                1,
                u64::from(u32::MAX),
                u64::from(u32::MAX),
                1,
                None,
                u32::MAX
            ),
            Err(-11)
        );
        assert_eq!(
            chunk_limits(2, u64::from(u32::MAX), u64::from(KERNEL_MAX), 1),
            Ok(KIND_KERNEL)
        );
        let kmax = u64::from(KERNEL_MAX);
        assert_eq!(
            chunk_gate(2, kmax - 16, kmax, 16, None, KERNEL_MAX),
            Ok(ChunkStep::Skip)
        );
        assert_eq!(
            chunk_gate(2, kmax - 16, kmax, 16, None, KERNEL_MAX - 1),
            Err(-10)
        );
        // saturating_add: offset just below u32::MAX with a legal total still
        // fails the size check first when total is over the kind max. When
        // total is legal, a gap at a huge offset is -10, not a wrap to 0.
        assert_eq!(
            chunk_gate(2, u64::from(u32::MAX), u64::from(KERNEL_MAX), 1, None, 0),
            Err(-10)
        );
        assert_eq!(
            chunk_gate(
                2,
                u64::from(u32::MAX),
                u64::from(KERNEL_MAX),
                1,
                Some(recv(2, KERNEL_MAX, KERNEL_MAX)),
                0
            ),
            Err(-10)
        );
    }

    #[test]
    fn error_code_table_pins_every_reject() {
        struct Case {
            name: &'static str,
            kind: u64,
            offset: u64,
            total: u64,
            len: u64,
            job: Option<JobView>,
            dest_len: u32,
            expect: Result<ChunkStep, i64>,
        }
        let cases = [
            Case {
                name: "kind 0",
                kind: 0,
                offset: 0,
                total: 16,
                len: 1,
                job: None,
                dest_len: 0,
                expect: Err(-4),
            },
            Case {
                name: "kind 3 boot",
                kind: 3,
                offset: 0,
                total: 16,
                len: 1,
                job: None,
                dest_len: 0,
                expect: Err(-4),
            },
            Case {
                name: "kind 4 json",
                kind: 4,
                offset: 0,
                total: 16,
                len: 1,
                job: None,
                dest_len: 0,
                expect: Err(-4),
            },
            Case {
                name: "kind 5 log",
                kind: 5,
                offset: 0,
                total: 16,
                len: 1,
                job: None,
                dest_len: 0,
                expect: Err(-4),
            },
            Case {
                name: "kind 6 live",
                kind: 6,
                offset: 0,
                total: 16,
                len: 1,
                job: None,
                dest_len: 0,
                expect: Err(-4),
            },
            Case {
                name: "kind 7 bak",
                kind: 7,
                offset: 0,
                total: 16,
                len: 1,
                job: None,
                dest_len: 0,
                expect: Err(-4),
            },
            Case {
                name: "kind u64::MAX",
                kind: u64::MAX,
                offset: 0,
                total: 16,
                len: 1,
                job: None,
                dest_len: 0,
                expect: Err(-4),
            },
            Case {
                name: "unknown kind beats empty total",
                kind: 9,
                offset: 0,
                total: 0,
                len: 1,
                job: None,
                dest_len: 0,
                expect: Err(-4),
            },
            Case {
                name: "len 0",
                kind: 1,
                offset: 0,
                total: 16,
                len: 0,
                job: None,
                dest_len: 0,
                expect: Err(-4),
            },
            Case {
                name: "len over chunk max",
                kind: 1,
                offset: 0,
                total: 16,
                len: CHUNK_MAX + 1,
                job: None,
                dest_len: 0,
                expect: Err(-4),
            },
            Case {
                name: "len at chunk max",
                kind: 1,
                offset: 0,
                total: CHUNK_MAX,
                len: CHUNK_MAX,
                job: None,
                dest_len: 0,
                expect: Ok(ChunkStep::Start),
            },
            Case {
                name: "offset u64::MAX",
                kind: 1,
                offset: u64::MAX,
                total: 16,
                len: 1,
                job: None,
                dest_len: 0,
                expect: Err(-4),
            },
            Case {
                name: "total u64::MAX",
                kind: 2,
                offset: 0,
                total: u64::MAX,
                len: 1,
                job: None,
                dest_len: 0,
                expect: Err(-4),
            },
            Case {
                name: "total 0",
                kind: 1,
                offset: 0,
                total: 0,
                len: 1,
                job: None,
                dest_len: 0,
                expect: Err(-11),
            },
            Case {
                name: "test total at max",
                kind: 1,
                offset: 0,
                total: u64::from(TEST_MAX),
                len: 1,
                job: None,
                dest_len: 0,
                expect: Ok(ChunkStep::Start),
            },
            Case {
                name: "test total over max",
                kind: 1,
                offset: 0,
                total: u64::from(TEST_MAX) + 1,
                len: 1,
                job: None,
                dest_len: 0,
                expect: Err(-11),
            },
            Case {
                name: "kernel total at max",
                kind: 2,
                offset: 0,
                total: u64::from(KERNEL_MAX),
                len: 1,
                job: None,
                dest_len: 0,
                expect: Ok(ChunkStep::Start),
            },
            Case {
                name: "kernel total over max",
                kind: 2,
                offset: 0,
                total: u64::from(KERNEL_MAX) + 1,
                len: 1,
                job: None,
                dest_len: 0,
                expect: Err(-11),
            },
            Case {
                name: "size -11 beats a later bad offset",
                kind: 1,
                offset: 8,
                total: 0,
                len: 1,
                job: Some(recv(1, 16, 0)),
                dest_len: 0,
                expect: Err(-11),
            },
            Case {
                name: "offset 0 no job",
                kind: 1,
                offset: 0,
                total: 32,
                len: 8,
                job: None,
                dest_len: 0,
                expect: Ok(ChunkStep::Start),
            },
            Case {
                name: "offset 0 with job",
                kind: 2,
                offset: 0,
                total: 4096,
                len: 16,
                job: Some(recv(2, 4096, 16)),
                dest_len: 0,
                expect: Ok(ChunkStep::Start),
            },
            Case {
                name: "offset equals progress",
                kind: 1,
                offset: 8,
                total: 32,
                len: 8,
                job: Some(recv(1, 32, 8)),
                dest_len: 0,
                expect: Ok(ChunkStep::Write),
            },
            Case {
                name: "duplicate last chunk",
                kind: 1,
                offset: 0 + 4,
                total: 32,
                len: 4,
                job: Some(recv(1, 32, 8)),
                dest_len: 0,
                expect: Ok(ChunkStep::Skip),
            },
            Case {
                name: "offset behind but length misses progress",
                kind: 1,
                offset: 4,
                total: 32,
                len: 8,
                job: Some(recv(1, 32, 8)),
                dest_len: 0,
                expect: Err(-10),
            },
            Case {
                name: "offset ahead of progress",
                kind: 1,
                offset: 12,
                total: 32,
                len: 4,
                job: Some(recv(1, 32, 8)),
                dest_len: 0,
                expect: Err(-10),
            },
            Case {
                name: "kind mismatch vs active job",
                kind: 2,
                offset: 8,
                total: 32,
                len: 8,
                job: Some(recv(1, 32, 8)),
                dest_len: 0,
                expect: Err(-10),
            },
            Case {
                name: "total mismatch vs active job",
                kind: 1,
                offset: 8,
                total: 40,
                len: 8,
                job: Some(recv(1, 32, 8)),
                dest_len: 0,
                expect: Err(-10),
            },
            Case {
                name: "non-receiving matching job skips",
                kind: 1,
                offset: 20,
                total: 32,
                len: 4,
                job: Some(done(1, 32, 32)),
                dest_len: 0,
                expect: Ok(ChunkStep::Skip),
            },
            Case {
                name: "no job last chunk dest matches",
                kind: 1,
                offset: 24,
                total: 32,
                len: 8,
                job: None,
                dest_len: 32,
                expect: Ok(ChunkStep::Skip),
            },
            Case {
                name: "no job last chunk dest short",
                kind: 1,
                offset: 24,
                total: 32,
                len: 8,
                job: None,
                dest_len: 31,
                expect: Err(-10),
            },
            Case {
                name: "no job last chunk dest long",
                kind: 1,
                offset: 24,
                total: 32,
                len: 8,
                job: None,
                dest_len: 33,
                expect: Err(-10),
            },
            Case {
                name: "no job dest empty",
                kind: 1,
                offset: 24,
                total: 32,
                len: 8,
                job: None,
                dest_len: 0,
                expect: Err(-10),
            },
            Case {
                name: "write past total still Write",
                kind: 1,
                offset: 28,
                total: 32,
                len: 8,
                job: Some(recv(1, 32, 28)),
                dest_len: 0,
                expect: Ok(ChunkStep::Write),
            },
            Case {
                name: "len beats size when both fail",
                kind: 2,
                offset: 0,
                total: u64::from(KERNEL_MAX) + 1,
                len: 0,
                job: None,
                dest_len: 0,
                expect: Err(-4),
            },
            Case {
                name: "width beats size when both fail",
                kind: 2,
                offset: u64::from(u32::MAX) + 1,
                total: u64::from(KERNEL_MAX) + 1,
                len: 1,
                job: None,
                dest_len: 0,
                expect: Err(-4),
            },
        ];
        for case in cases {
            let got = chunk_gate(
                case.kind,
                case.offset,
                case.total,
                case.len,
                case.job,
                case.dest_len,
            );
            assert_eq!(got, case.expect, "{}", case.name);
        }
    }
}
