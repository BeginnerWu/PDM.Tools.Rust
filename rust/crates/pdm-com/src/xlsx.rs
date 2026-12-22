//! xlsx 读取（calamine）与通用表格辅助。

use calamine::{open_workbook_auto, Data, Reader};
use std::path::Path;

/// 第一个工作表的值网格（字符串化，1 基索引用 `get(row, col)` 访问）。
pub struct Sheet {
    rows: Vec<Vec<String>>,
}

fn fmt_float(f: f64) -> String {
    if f.fract() == 0.0 && f.abs() < 1e15 {
        format!("{}", f as i64)
    } else {
        let s = format!("{f}");
        s
    }
}

fn cell_string(cell: &Data) -> String {
    match cell {
        Data::Empty => String::new(),
        Data::String(s) => s.clone(),
        Data::Int(i) => i.to_string(),
        Data::Float(f) => fmt_float(*f),
        Data::Bool(b) => {
            if *b {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        Data::DateTime(dt) => format!("{}", dt.as_f64()),
        Data::DateTimeIso(s) => s.clone(),
        Data::DurationIso(s) => s.clone(),
        Data::Error(e) => format!("{e}"),
    }
}

impl Sheet {
    pub fn open(path: &Path) -> Result<Sheet, String> {
        let mut wb = open_workbook_auto(path).map_err(|e| format!("打开Excel文件失败：{e}"))?;
        let range = match wb.worksheet_range_at(0) {
            Some(Ok(r)) => r,
            Some(Err(e)) => return Err(format!("读取工作表失败：{e}")),
            None => return Err("工作簿中没有工作表".to_string()),
        };
        let Some((sr, sc)) = range.start() else {
            return Ok(Sheet { rows: Vec::new() });
        };
        let Some((er, ec)) = range.end() else {
            return Ok(Sheet { rows: Vec::new() });
        };
        let nrows = er as usize + 1;
        let ncols = ec as usize + 1;
        let mut rows = vec![vec![String::new(); ncols]; nrows];
        for (r, row) in range.rows().enumerate() {
            let ar = sr as usize + r;
            if ar >= nrows {
                break;
            }
            for (c, cell) in row.iter().enumerate() {
                let ac = sc as usize + c;
                if ac >= ncols {
                    break;
                }
                rows[ar][ac] = cell_string(cell);
            }
        }
        Ok(Sheet { rows })
    }

    pub fn max_row(&self) -> u32 {
        self.rows.len() as u32
    }

    pub fn max_col(&self) -> u32 {
        self.rows.iter().map(|r| r.len()).max().unwrap_or(0) as u32
    }

    /// 1 基 `(row, col)` 取值；越界返回空串。
    pub fn get(&self, row: u32, col: u32) -> String {
        if row == 0 || col == 0 {
            return String::new();
        }
        self.rows
            .get((row - 1) as usize)
            .and_then(|r| r.get((col - 1) as usize))
            .cloned()
            .unwrap_or_default()
    }

    /// 指定列最后一个非空单元格的行号（对应 Excel `End(xlUp).Row`）。
    pub fn last_non_empty_row(&self, col: u32) -> u32 {
        let mut r = self.max_row();
        while r >= 1 {
            if !self.get(r, col).is_empty() {
                return r;
            }
            r -= 1;
        }
        0
    }
}
