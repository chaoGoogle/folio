use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::error::BatchError;

/// 多页合一（N-up）排版参数
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NUpLayout {
    One = 1,
    Two = 2,
    Four = 4,
    Six = 6,
    Nine = 9,
    Sixteen = 16,
}

impl NUpLayout {
    /// 执行 `pages per side` 内部处理逻辑（所属模块：`print_queue`）。
    pub fn pages_per_side(self) -> u32 {
        self as u32
    }
}

/// 单个待打印文件条目
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrintJobInput {
    pub file_path: PathBuf,
    /// 文档逻辑页数（>= 1）
    pub page_count: u32,
    /// 本文件份数（为 0 时使用全局 default_copies）
    pub copies: u32,
}

/// 严格按序打印队列配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderedPrintOptions {
    /// 目标打印机名称；为 None 时使用系统默认打印机
    pub printer_name: Option<String>,
    /// 全局默认打印份数（>= 1）
    pub default_copies: u32,
    /// 多页合一（N-up）参数
    pub n_up: NUpLayout,
    /// 是否双面打印
    pub duplex: bool,
    /// 是否逐份打印（Collate）
    pub collate: bool,
    /// 相邻任务派发间隔（毫秒），用于防止 Windows 打印假脱机服务并发乱序
    pub inter_job_delay_ms: u64,
    /// 是否验证文件在磁盘存在
    pub verify_files_exist: bool,
    /// 演练模式（仅校验顺序与计划，不实际触发打印假脱机）
    pub dry_run: bool,
}

impl Default for OrderedPrintOptions {
    /// 返回 `print_queue` 结构的默认配置实例。
    fn default() -> Self {
        Self {
            printer_name: None,
            default_copies: 1,
            n_up: NUpLayout::One,
            duplex: false,
            collate: true,
            inter_job_delay_ms: 300,
            verify_files_exist: true,
            dry_run: true,
        }
    }
}

/// 计划中的单条打印任务
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlannedPrintJob {
    /// 严格递增序号（1..=N）
    pub sequence_no: usize,
    pub job_id: String,
    pub file_path: PathBuf,
    pub logical_pages: u32,
    pub copies: u32,
    pub n_up: u32,
    pub duplex: bool,
    /// 单份所需物理纸张数
    pub sheets_per_copy: u32,
    /// 该任务总物理纸张数
    pub total_sheets: u32,
    /// Windows 打印派发命令预览
    pub windows_command_preview: String,
}

/// 完整有序打印计划
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderedPrintPlan {
    pub printer_name: String,
    pub jobs: Vec<PlannedPrintJob>,
    pub total_jobs: usize,
    pub total_logical_pages: u32,
    pub total_physical_sheets: u32,
    /// 基于严格顺序与文件列表计算的防乱序校验码（FNV-1a 64-bit hex）
    pub order_checksum: String,
}

/// 单条打印派发记录
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DispatchedPrintJob {
    pub sequence_no: usize,
    pub job_id: String,
    pub file_path: PathBuf,
    pub dispatched: bool,
}

/// 有序打印执行结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrintExecutionReport {
    pub plan_checksum: String,
    pub executed_sequence: Vec<usize>,
    pub order_verified: bool,
    pub dry_run: bool,
    pub dispatched_jobs: Vec<DispatchedPrintJob>,
}

/// 按严格列表顺序生成 Windows 打印任务队列计划，计算份数与多页合一（N-up）物理纸张数并生成防乱序校验码
pub fn build_ordered_print_plan(
    inputs: &[PrintJobInput],
    options: &OrderedPrintOptions,
) -> Result<OrderedPrintPlan, BatchError> {
    if inputs.is_empty() {
        return Err(BatchError::EmptyInput);
    }
    if options.default_copies == 0 {
        return Err(BatchError::InvalidParameter(
            "default_copies 必须 >= 1".to_string(),
        ));
    }

    let printer_name = options
        .printer_name
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "DEFAULT_PRINTER".to_string());

    let n_up_val = options.n_up.pages_per_side();
    let mut jobs = Vec::with_capacity(inputs.len());
    let mut total_logical_pages = 0u32;
    let mut total_physical_sheets = 0u32;

    for (idx, input) in inputs.iter().enumerate() {
        if options.verify_files_exist && !input.file_path.is_file() {
            return Err(BatchError::InputNotFound(input.file_path.clone()));
        }
        if input.page_count == 0 {
            return Err(BatchError::InvalidParameter(format!(
                "文件 {} 的页数必须 >= 1",
                input.file_path.display()
            )));
        }

        let copies = if input.copies == 0 {
            options.default_copies
        } else {
            input.copies
        };

        // 向上取整计算 N-up 后单面数，再按双面选项折算物理纸张数
        let sides_per_copy = input.page_count.div_ceil(n_up_val);
        let sheets_per_copy = if options.duplex {
            sides_per_copy.div_ceil(2)
        } else {
            sides_per_copy
        };
        let total_sheets = sheets_per_copy.saturating_mul(copies);

        let sequence_no = idx + 1;
        let job_id = format!("PRINT-{sequence_no:04}");
        let windows_command_preview =
            build_windows_print_command(&input.file_path, &printer_name, copies, n_up_val);

        total_logical_pages = total_logical_pages
            .saturating_add(input.page_count.saturating_mul(copies));
        total_physical_sheets = total_physical_sheets.saturating_add(total_sheets);

        jobs.push(PlannedPrintJob {
            sequence_no,
            job_id,
            file_path: input.file_path.clone(),
            logical_pages: input.page_count,
            copies,
            n_up: n_up_val,
            duplex: options.duplex,
            sheets_per_copy,
            total_sheets,
            windows_command_preview,
        });
    }

    let order_checksum = compute_order_checksum(&printer_name, &jobs);
    let total_jobs = jobs.len();

    Ok(OrderedPrintPlan {
        printer_name,
        jobs,
        total_jobs,
        total_logical_pages,
        total_physical_sheets,
        order_checksum,
    })
}

/// 校验打印计划防乱序完整性并严格按序派发任务。
///
/// - 派发前会校验 `sequence_no` 严格等于 `1..=N` 且重新比对 `order_checksum`，若发现外部篡改或乱序立即拒绝执行。
/// - `dry_run = true` 时在全平台执行完整顺序校验与模拟派发；`dry_run = false` 时在 Windows 上逐条调用 PowerShell 打印适配层并等待假脱机间隔。
pub fn execute_ordered_print(
    plan: &OrderedPrintPlan,
    options: &OrderedPrintOptions,
) -> Result<PrintExecutionReport, BatchError> {
    if plan.jobs.is_empty() {
        return Err(BatchError::EmptyInput);
    }

    // 1. 严格校验序号连续单调递增 (1..=N)
    for (idx, job) in plan.jobs.iter().enumerate() {
        let expected_seq = idx + 1;
        if job.sequence_no != expected_seq {
            return Err(BatchError::PrintOrderMismatch(format!(
                "位置 {idx} 期望序号 {expected_seq}，实际为 {}",
                job.sequence_no
            )));
        }
    }

    // 2. 校验防乱序校验码
    let recalculated = compute_order_checksum(&plan.printer_name, &plan.jobs);
    if recalculated != plan.order_checksum {
        return Err(BatchError::PrintOrderMismatch(format!(
            "order_checksum 不匹配（期望 {}, 实际 {}），队列可能已被篡改或重排",
            plan.order_checksum, recalculated
        )));
    }

    let mut executed_sequence = Vec::with_capacity(plan.jobs.len());
    let mut dispatched_jobs = Vec::with_capacity(plan.jobs.len());

    for (idx, job) in plan.jobs.iter().enumerate() {
        if !options.dry_run {
            dispatch_windows_print_job(job, &plan.printer_name)?;
            if options.inter_job_delay_ms > 0 && idx + 1 < plan.jobs.len() {
                std::thread::sleep(Duration::from_millis(options.inter_job_delay_ms));
            }
        }

        executed_sequence.push(job.sequence_no);
        dispatched_jobs.push(DispatchedPrintJob {
            sequence_no: job.sequence_no,
            job_id: job.job_id.clone(),
            file_path: job.file_path.clone(),
            dispatched: !options.dry_run,
        });
    }

    let expected: Vec<usize> = (1..=plan.jobs.len()).collect();
    let order_verified = executed_sequence == expected;

    Ok(PrintExecutionReport {
        plan_checksum: plan.order_checksum.clone(),
        executed_sequence,
        order_verified,
        dry_run: options.dry_run,
        dispatched_jobs,
    })
}

/// 构建 `windows print command`（所属模块：`print_queue`）。
fn build_windows_print_command(
    file_path: &std::path::Path,
    printer_name: &str,
    copies: u32,
    n_up: u32,
) -> String {
    let escaped_path = file_path.to_string_lossy().replace('\'', "''");
    // 与 dispatch_windows_print_job 保持一致：默认打印机用裸 -Verb Print（不传打印机名），
    // 否则预览串会显示一台名为 DEFAULT_PRINTER 的打印机，与实际派发的命令不符。
    let body = if printer_name == "DEFAULT_PRINTER" {
        format!(
            "for ($i=0; $i -lt {copies}; $i++) {{ Start-Process -FilePath '{escaped_path}' -Verb Print -Wait }}"
        )
    } else {
        let escaped_printer = printer_name.replace('"', "").replace('\'', "''");
        format!(
            "for ($i=0; $i -lt {copies}; $i++) {{ Start-Process -FilePath '{escaped_path}' -Verb PrintTo -ArgumentList '\"{escaped_printer}\"' -Wait }}"
        )
    };
    format!("{body} # n-up={n_up}")
}

/// 计算 `order checksum`（所属模块：`print_queue`）。
fn compute_order_checksum(printer_name: &str, jobs: &[PlannedPrintJob]) -> String {
    // 确定性 FNV-1a 64-bit 哈希，避免额外加密库依赖
    let mut hash: u64 = 0xcbf29ce484222325;
    let mut feed = |bytes: &[u8]| {
        for &b in bytes {
            hash ^= b as u64;
            hash = hash.wrapping_mul(0x100000001b3);
        }
    };

    feed(printer_name.as_bytes());
    feed(b"|");
    for job in jobs {
        feed(&job.sequence_no.to_le_bytes());
        feed(job.job_id.as_bytes());
        feed(job.file_path.to_string_lossy().as_bytes());
        feed(&job.copies.to_le_bytes());
        feed(&job.n_up.to_le_bytes());
        feed(&[u8::from(job.duplex)]);
        feed(b";");
    }
    format!("{hash:016x}")
}

/// 分发处理 `windows print job`（所属模块：`print_queue`）。
#[cfg(windows)]
fn dispatch_windows_print_job(
    job: &PlannedPrintJob,
    printer_name: &str,
) -> Result<(), BatchError> {
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let escaped_path = job.file_path.to_string_lossy().replace('\'', "''");
    let escaped_printer = printer_name.replace('"', "").replace('\'', "''");
    let ps_script = if printer_name == "DEFAULT_PRINTER" {
        format!(
            "for ($i=0; $i -lt {}; $i++) {{ Start-Process -FilePath '{}' -Verb Print -Wait }}",
            job.copies, escaped_path
        )
    } else {
        format!(
            "for ($i=0; $i -lt {}; $i++) {{ Start-Process -FilePath '{}' -Verb PrintTo -ArgumentList '\"{}\"' -Wait }}",
            job.copies, escaped_path, escaped_printer
        )
    };

    let output = Command::new("powershell")
        .creation_flags(CREATE_NO_WINDOW)
        .args(["-NoProfile", "-NonInteractive", "-Command", &ps_script])
        .output()?;

    if !output.status.success() {
        return Err(BatchError::PrintDispatchFailed {
            job_id: job.job_id.clone(),
            message: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        });
    }
    Ok(())
}

/// 分发处理 `windows print job`（所属模块：`print_queue`）。
#[cfg(not(windows))]
fn dispatch_windows_print_job(
    _job: &PlannedPrintJob,
    _printer_name: &str,
) -> Result<(), BatchError> {
    Err(BatchError::UnsupportedPlatform)
}


/// Build CUPS `lp` command arguments for Linux & macOS strict-order batch printing.
/// 构建 `cups lp args`（所属模块：`print_queue`）。
pub fn build_cups_lp_args(job: &PlannedPrintJob, options: &OrderedPrintOptions) -> Vec<String> {
    let mut args = Vec::new();
    if let Some(printer) = &options.printer_name {
        if !printer.trim().is_empty() {
            args.push("-d".to_string());
            args.push(printer.clone());
        }
    }
    args.push("-n".to_string());
    args.push(job.copies.max(1).to_string());
    let nup = options.n_up.pages_per_side();
    if nup > 1 {
        args.push("-o".to_string());
        args.push(format!("number-up={nup}"));
    }
    if options.duplex {
        args.push("-o".to_string());
        args.push("sides=two-sided-long-edge".to_string());
    }
    args.push("--".to_string());
    args.push(job.file_path.display().to_string());
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_build_and_execute_ordered_print_plan_nup_and_copies() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("01_cover.pdf");
        let b = dir.path().join("02_body.pdf");
        let c = dir.path().join("03_appendix.pdf");
        std::fs::write(&a, b"%PDF-1.4").unwrap();
        std::fs::write(&b, b"%PDF-1.4").unwrap();
        std::fs::write(&c, b"%PDF-1.4").unwrap();

        let inputs = vec![
            PrintJobInput {
                file_path: a.clone(),
                page_count: 1,
                copies: 0, // 使用 default_copies = 2
            },
            PrintJobInput {
                file_path: b.clone(),
                page_count: 9, // 4-up -> 3 面；双面 -> 2 张/份；3 份 -> 6 张
                copies: 3,
            },
            PrintJobInput {
                file_path: c.clone(),
                page_count: 4, // 4-up -> 1 面；双面 -> 1 张/份；2 份 -> 2 张
                copies: 0,
            },
        ];

        let opts = OrderedPrintOptions {
            printer_name: Some("HP LaserJet Pro".to_string()),
            default_copies: 2,
            n_up: NUpLayout::Four,
            duplex: true,
            collate: true,
            inter_job_delay_ms: 0,
            verify_files_exist: true,
            dry_run: true,
        };

        let plan = build_ordered_print_plan(&inputs, &opts).unwrap();
        assert_eq!(plan.total_jobs, 3);
        assert_eq!(plan.jobs[0].sequence_no, 1);
        assert_eq!(plan.jobs[0].sheets_per_copy, 1);
        assert_eq!(plan.jobs[0].total_sheets, 2);

        assert_eq!(plan.jobs[1].sequence_no, 2);
        assert_eq!(plan.jobs[1].sheets_per_copy, 2);
        assert_eq!(plan.jobs[1].total_sheets, 6);

        assert_eq!(plan.jobs[2].sequence_no, 3);
        assert_eq!(plan.jobs[2].sheets_per_copy, 1);
        assert_eq!(plan.jobs[2].total_sheets, 2);

        assert_eq!(plan.total_physical_sheets, 10);
        // 1*2 + 9*3 + 4*2 = 37
        assert_eq!(plan.total_logical_pages, 37);

        let report = execute_ordered_print(&plan, &opts).unwrap();
        assert!(report.order_verified);
        assert_eq!(report.executed_sequence, vec![1, 2, 3]);
    }

    #[test]
    fn test_execute_ordered_print_blocks_out_of_order_tampering() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("first.pdf");
        let b = dir.path().join("second.pdf");
        std::fs::write(&a, b"%PDF-1.4").unwrap();
        std::fs::write(&b, b"%PDF-1.4").unwrap();

        let opts = OrderedPrintOptions::default();
        let mut plan = build_ordered_print_plan(
            &[
                PrintJobInput {
                    file_path: a,
                    page_count: 2,
                    copies: 1,
                },
                PrintJobInput {
                    file_path: b,
                    page_count: 3,
                    copies: 1,
                },
            ],
            &opts,
        )
        .unwrap();

        // 模拟队列被意外重排（交换位置但未更新校验码）
        plan.jobs.swap(0, 1);
        let err = execute_ordered_print(&plan, &opts).unwrap_err();
        assert!(matches!(err, BatchError::PrintOrderMismatch(_)));

        // 即使强行篡改回 1, 2 序号，order_checksum 依然能拦截乱序
        plan.jobs[0].sequence_no = 1;
        plan.jobs[1].sequence_no = 2;
        let err2 = execute_ordered_print(&plan, &opts).unwrap_err();
        assert!(matches!(err2, BatchError::PrintOrderMismatch(_)));
    }

    #[test]
    fn test_build_cups_lp_args_for_linux_and_macos() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("invoice.pdf");
        std::fs::write(&f, b"%PDF-1.4").unwrap();
        let opts = OrderedPrintOptions {
            printer_name: Some("HP_OfficeJet".into()),
            n_up: NUpLayout::Four,
            duplex: true,
            ..Default::default()
        };
        let plan = build_ordered_print_plan(
            &[PrintJobInput { file_path: f.clone(), page_count: 4, copies: 2 }],
            &opts,
        ).unwrap();
        let args = build_cups_lp_args(&plan.jobs[0], &opts);
        assert!(args.contains(&"-d".to_string()) && args.contains(&"HP_OfficeJet".to_string()));
        assert!(args.contains(&"number-up=4".to_string()));
        assert!(args.contains(&"sides=two-sided-long-edge".to_string()));
        assert_eq!(args.last().unwrap(), &f.display().to_string());
    }
}
