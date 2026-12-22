//! COM 端到端冒烟测试（需先注册 pdm_com.dll 并让程序目录或其副本可被 COM 加载）：
//! `cargo run -p pdm-com --example com_smoke`
//!
//! 验证 7 个 COM 类可创建、IDispatch 参数/返回值/异常描述往返正常，
//! 并通过 COM 走通 `output.xlsx` 合规性检查与物料申请单生成。

use calamine::{open_workbook_auto, Reader};
use pdm_automation::{Arg, Dispatch};
use rust_xlsxwriter::Workbook;
use std::path::Path;

fn create(progid: &str) -> Result<Dispatch, String> {
    Dispatch::create(progid).map_err(|e| e.to_string())
}

fn main() {
    let mut failures = 0u32;

    let progids = [
        "CatiaInterop.CatiaPartToProduct",
        "CatiaInterop.CatiaInitProperties",
        "CatiaInterop.CatiaAddProperties",
        "CatiaExportToExcel.CatiaExportProperties",
        "ExcelImportToCatia.CatiaImportProperties",
        "ExcelComplianceChecker.OutputComplianceChecker",
        "ExcelApplicationGenerator.ApplicationGenerator",
    ];
    for p in progids {
        match create(p) {
            Ok(_) => println!("[ OK ] CreateObject {p}"),
            Err(e) => {
                println!("[FAIL] CreateObject {p}: {e}");
                failures += 1;
            }
        }
    }

    // 错误路径：文件不存在 → COM 异常描述原样返回
    let checker = create("ExcelComplianceChecker.OutputComplianceChecker").expect("create checker");
    match checker.call(
        "CheckOutputCompliance",
        &[Arg::Str(r"C:\pdm_com_smoke_no_such_dir_98765".to_string())],
    ) {
        Err(e) if e.contains("文件不存在") => println!("[ OK ] 异常描述透传: {e}"),
        other => {
            println!("[FAIL] 期望 '文件不存在'，实际: {other:?}");
            failures += 1;
        }
    }

    // 未知成员
    match checker.call("NoSuchMember", &[]) {
        Err(e) if e.contains("NoSuchMember") || e.contains("不支持") => println!("[ OK ] 未知成员报错: {e}"),
        other => {
            println!("[FAIL] 未知成员应报错，实际: {other:?}");
            failures += 1;
        }
    }

    // 空属性数组校验
    let adder = create("CatiaInterop.CatiaAddProperties").expect("create add props");
    match adder.call("AddProperties", &[Arg::StrArray(vec![])]) {
        Err(e) if e.contains("属性名参数无效") => println!("[ OK ] 空属性数组校验: {e}"),
        other => {
            println!("[FAIL] 空属性数组应报错，实际: {other:?}");
            failures += 1;
        }
    }

    // 通过 COM 执行合规性检查 + 生成物料申请单
    let dir = std::env::temp_dir().join(format!("pdm_com_smoke_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let output = dir.join("output.xlsx");
    write_output(&output, false);

    let formatted = checker.call(
        "CheckOutputComplianceFormatted",
        &[Arg::Str(dir.to_string_lossy().to_string())],
    );
    match formatted {
        Ok(Arg::Str(s)) if !s.is_empty() && s.contains("零件信息填写不完整") => {
            println!("[ OK ] CheckOutputComplianceFormatted(非法数据)\n{s}");
        }
        other => {
            println!("[FAIL] 非法数据应返回分组错误，实际: {other:?}");
            failures += 1;
        }
    }

    // 合法数据：合规性检查通过
    write_output(&output, true);
    match checker.call(
        "CheckOutputComplianceFormatted",
        &[Arg::Str(dir.to_string_lossy().to_string())],
    ) {
        Ok(Arg::Str(s)) if s.is_empty() => println!("[ OK ] CheckOutputComplianceFormatted(合法数据) 通过"),
        other => {
            println!("[FAIL] 合法数据应通过，实际: {other:?}");
            failures += 1;
        }
    }

    let generator = create("ExcelApplicationGenerator.ApplicationGenerator").expect("create generator");
    match generator.call("GenerateApplication", &[Arg::Str(dir.to_string_lossy().to_string())]) {
        Ok(Arg::Str(s)) if s.is_empty() => {
            let app = dir.join("application.xlsx");
            if app.is_file() {
                let mut wb = open_workbook_auto(&app).unwrap();
                let range = wb.worksheet_range_at(0).unwrap().unwrap();
                let rows: Vec<Vec<String>> = range
                    .rows()
                    .map(|r| r.iter().map(|c| c.to_string()).collect())
                    .collect();
                let header: Vec<&str> = rows[0].iter().map(|s| s.as_str()).collect();
                println!("[ OK ] GenerateApplication: {} 行，表头={:?}", rows.len(), header);
                if rows.len() == 5 && header.contains(&"料品形态") {
                    println!("[ OK ] application.xlsx 内容符合预期（1 行数据 + 3 行 Y 码原料）");
                } else {
                    println!("[FAIL] application.xlsx 行数或表头不符合预期");
                    failures += 1;
                }
            } else {
                println!("[FAIL] application.xlsx 未生成");
                failures += 1;
            }
        }
        other => {
            println!("[FAIL] GenerateApplication 失败: {other:?}");
            failures += 1;
        }
    }

    let _ = std::fs::remove_dir_all(&dir);
    if failures == 0 {
        println!("\n全部 COM 冒烟测试通过");
    } else {
        println!("\n有 {failures} 项失败");
        std::process::exit(1);
    }
}

fn write_output(path: &Path, valid: bool) {
    let headers = [
        "零件名称", "零件图号", "产品分类代码", "产品料号", "料品形态", "原料1", "原料1料号", "原料1重量", "原料2", "原料2料号",
        "原料2重量", "原料3", "原料3料号", "原料3重量",
    ];
    let row: Vec<&str> = if valid {
        vec!["总成A", "654321-", "123456-", "123456-0001", "自制件", "钢板", "A123-", "1.5", "螺丝", "B456-", "0.5", "油漆", "C789-", "2"]
    } else {
        vec!["总成B", "234567-", "12345-", "123456-00012", "", "钢板", "", "", "", "", "", "", "", ""]
    };
    let mut wb = Workbook::new();
    let ws = wb.add_worksheet();
    for (c, h) in headers.iter().enumerate() {
        ws.write_string(0, c as u16, *h).unwrap();
    }
    for (c, v) in row.iter().enumerate() {
        if !v.is_empty() {
            ws.write_string(1, c as u16, *v).unwrap();
        }
    }
    wb.save(path).unwrap();
}
