//! 四个 Excel 读写组件：
//! - CatiaExportProperties：CATIA 树 → output.xlsx（红底标记缺失属性、料品形态下拉验证）
//! - CatiaImportProperties：output.xlsx → CATIA（回写零件图号、自定义属性）
//! - OutputComplianceChecker：output.xlsx 合规性检查与分组错误信息
//! - ApplicationGenerator：output.xlsx → application.xlsx 物料申请单
//!
//! Excel 读写使用纯 Rust 的 rust_xlsxwriter / calamine，无需安装或启动 Excel 进程。

use crate::catia::{self, DocKind};
use crate::xlsx::Sheet;
use pdm_automation::{Arg, Dispatch};
use regex::Regex;
use rust_xlsxwriter::{Color, DataValidation, DataValidationErrorStyle, Format, Workbook, Worksheet, XlsxError};
use std::collections::{HashMap, HashSet};
use std::path::Path;

const MAT_PROPS: [&str; 9] = [
    "原料1", "原料1料号", "原料1重量", "原料2", "原料2料号", "原料2重量", "原料3", "原料3料号", "原料3重量",
];
const ACTIVE_FAIL: &str = "COM连接失败！错误代码：-2147221021，请确保CATIA已经启动并且正在运行。";

fn xlsx_err(e: XlsxError) -> String {
    format!("Excel操作失败：{e}")
}

fn catia_docs_count(catia: &Dispatch) -> Result<i32, String> {
    let docs = catia::get_disp(catia, "Documents")?;
    catia::get_int(&docs, "Count")
}

// ============================ 导出：CATIA → output.xlsx ============================

pub fn export_properties(save_path: &str, props: &[String]) -> Result<(), String> {
    let _doc_trace = catia::ActiveDocTrace::new("export_properties");
    // 合并固定原料属性，避免重复
    let mut all_props: Vec<String> = props.to_vec();
    for m in MAT_PROPS {
        if !all_props.iter().any(|p| p == m) {
            all_props.push(m.to_string());
        }
    }

    let catia = catia::active_catia().map_err(|_| ACTIVE_FAIL.to_string())?;
    if catia_docs_count(&catia)? == 0 {
        return Err("请先打开一个CATIA文档！".to_string());
    }
    let active = catia::get_disp(&catia, "ActiveDocument")?;
    if catia::doc_kind(&active) != DocKind::Product {
        return Err("当前文档不是ProductDocument！".to_string());
    }
    let product_doc = active;
    let root = catia::get_disp(&product_doc, "Product").map_err(|_| "ProductDocument 无法获取根产品！".to_string())?;

    let mut workbook = Workbook::new();
    let worksheet = workbook.add_worksheet();

    // 表头：固定 零件名称 / 零件图号 + 其余属性（跳过空名与重复的固定列）
    let mut headers: Vec<String> = vec!["零件名称".to_string(), "零件图号".to_string()];
    for p in &all_props {
        if !p.trim().is_empty() && p != "零件名称" && p != "零件图号" {
            headers.push(p.clone());
        }
    }
    for (i, h) in headers.iter().enumerate() {
        worksheet.write_string(0, i as u16, h).map_err(xlsx_err)?;
    }

    let red = Format::new().set_background_color(Color::Red);
    let mut row: u32 = 1; // 0 基；数据从第 2 行开始
    export_product_recursive(&root, worksheet, &mut row, &all_props, &red)?;

    // 料品形态列：下拉数据验证（采用“更新部分代码，增加新功能”分支的 4 个选项）
    let last_row_1based = row; // 1 基最后一行行号
    if let Some(lpx_idx) = headers.iter().position(|h| h.trim() == "料品形态") {
        if last_row_1based >= 2 {
            let dv = DataValidation::new()
                .allow_list_strings(&["自制件", "外购件", "外协件", "标准件"])
                .map_err(xlsx_err)?
                .ignore_blank(true)
                .show_dropdown(true)
                .set_error_style(DataValidationErrorStyle::Stop)
                .show_input_message(true)
                .show_error_message(true);
            worksheet
                .add_data_validation(1, lpx_idx as u16, last_row_1based - 1, lpx_idx as u16, &dv)
                .map_err(xlsx_err)?;
        }
    }

    worksheet.autofit();
    workbook.save(save_path).map_err(xlsx_err)?;
    Ok(())
}

fn export_product_recursive(
    product: &Dispatch,
    worksheet: &mut Worksheet,
    row: &mut u32,
    props: &[String],
    red: &Format,
) -> Result<(), String> {
    if *row >= 1_048_576 {
        return Err("行数超过 Excel 工作表上限。".to_string());
    }
    let prod_name = catia::get_str(product, "Name")?;
    let part_number = catia::get_str(product, "PartNumber")?;

    // 读取自定义属性字典（名称去掉 '\' 前缀，忽略大小写；出错时保留已读取的部分）
    let mut prop_dict: HashMap<String, String> = HashMap::new();
    let _ = (|| -> Result<(), String> {
        let ref_prod = catia::get_disp(product, "ReferenceProduct")?;
        let user_props = catia::get_disp(&ref_prod, "UserRefProperties")?;
        let count = catia::get_int(&user_props, "Count")?;
        if count > 0 {
            for i in 1..=count {
                let param = catia::item(&user_props, i)?;
                let mut name = catia::get_str(&param, "Name")?;
                if let Some(pos) = name.rfind('\\') {
                    name = name[pos + 1..].to_string();
                }
                let value = catia::get(&param, "ValueAsString")?.string();
                prop_dict.insert(name.trim().to_lowercase(), value);
            }
        }
        Ok(())
    })();

    let r = *row;
    worksheet.write_string(r, 0, &prod_name).map_err(xlsx_err)?;
    worksheet.write_string(r, 1, &part_number).map_err(xlsx_err)?;
    let mut col: u16 = 2;
    for p in props {
        if !p.trim().is_empty() && p != "零件名称" && p != "零件图号" {
            match prop_dict.get(&p.trim().to_lowercase()) {
                Some(v) => {
                    worksheet.write_string(r, col, v).map_err(xlsx_err)?;
                }
                None => {
                    worksheet.write_string_with_format(r, col, "", red).map_err(xlsx_err)?;
                }
            }
            if col == u16::MAX {
                return Err("列数超过 Excel 工作表上限。".to_string());
            }
            col += 1;
        }
    }
    *row += 1;

    // 递归子零件
    if let Some(products) = catia::get_opt(product, "Products") {
        let count = catia::get_int(&products, "Count").unwrap_or(0);
        for i in 1..=count {
            if let Ok(sub) = catia::item(&products, i) {
                export_product_recursive(&sub, worksheet, row, props, red)?;
            }
        }
    }
    Ok(())
}

// ============================ 导入：output.xlsx → CATIA ============================

pub fn import_properties(excel_path: &str) -> Result<(), String> {
    let _doc_trace = catia::ActiveDocTrace::new("import_properties");
    let catia = catia::active_catia().map_err(|_| ACTIVE_FAIL.to_string())?;
    if catia_docs_count(&catia)? == 0 {
        return Err("请先打开一个CATIA文档！".to_string());
    }
    let active = catia::get_disp(&catia, "ActiveDocument")?;
    if catia::doc_kind(&active) != DocKind::Product {
        return Err("当前文档不是ProductDocument！".to_string());
    }
    let product_doc = active;
    let root = catia::get_disp(&product_doc, "Product")?;

    let sheet = Sheet::open(Path::new(excel_path)).map_err(|e| format!("打开Excel文件失败：{e}"))?;
    let last_row = sheet.max_row();
    let last_col = sheet.max_col();

    // 自动读取表头（忽略大小写）
    let mut props: Vec<String> = Vec::new();
    let mut header_dict: HashMap<String, u32> = HashMap::new();
    for col in 1..=last_col {
        let raw = sheet.get(1, col);
        if raw.is_empty() {
            continue;
        }
        let h = raw.trim().to_string();
        if h.is_empty() {
            continue;
        }
        props.push(h.clone());
        header_dict.insert(h.to_lowercase(), col);
    }

    for row in 2..=last_row {
        let prod_name = sheet.get(row, 1);
        let part_number = sheet.get(row, 2);
        if prod_name.trim().is_empty() && part_number.trim().is_empty() {
            break; // 空行结束
        }
        let Some(target) = find_product_by_name(&root, &prod_name) else {
            continue;
        };

        // 回写零件图号（每步失败单独忽略，与原版一致）
        let _ = (|| -> Result<(), String> {
            catia::put(&target, "PartNumber", Arg::Str(part_number.clone()))?;
            if let Ok(ref_prod) = catia::get_disp(&target, "ReferenceProduct") {
                let _ = catia::put(&ref_prod, "PartNumber", Arg::Str(part_number.clone()));
            }
            let _ = catia::call_unit(&target, "Update", &[]);
            let _ = catia::call_unit(&product_doc, "Save", &[]);
            let _ = catia::put(&catia, "RefreshDisplay", Arg::Bool(true));
            Ok(())
        })();

        let Ok(ref_prod) = catia::get_disp(&target, "ReferenceProduct") else {
            continue;
        };
        let Ok(kw_params) = catia::get_disp(&ref_prod, "UserRefProperties") else {
            continue;
        };
        if catia::get_int(&kw_params, "Count").unwrap_or(0) <= 0 {
            continue;
        }

        for prop in &props {
            if prop.trim().is_empty() || prop == "零件名称" || prop == "零件图号" {
                continue;
            }
            let Some(&col) = header_dict.get(&prop.to_lowercase()) else {
                continue;
            };
            let new_val = sheet.get(row, col);
            let count = catia::get_int(&kw_params, "Count").unwrap_or(0);
            for j in 1..=count {
                let param = catia::item(&kw_params, j)?;
                let mut name = catia::get_str(&param, "Name")?;
                if let Some(pos) = name.rfind('\\') {
                    name = name[pos + 1..].to_string();
                }
                if name.trim().eq_ignore_ascii_case(prop.trim()) {
                    // 只更新已存在的属性
                    param
                        .call("ValuateFromString", &[Arg::Str(new_val.clone())])
                        .map_err(|e| format!("设置属性 {prop} 失败：{e}"))?;
                    break;
                }
            }
        }
    }
    Ok(())
}

fn find_product_by_name(product: &Dispatch, name: &str) -> Option<Dispatch> {
    if let Ok(cur) = catia::get_str(product, "Name") {
        if cur == name {
            return Some(product.clone());
        }
    }
    if let Some(products) = catia::get_opt(product, "Products") {
        let count = catia::get_int(&products, "Count").unwrap_or(0);
        for i in 1..=count {
            if let Ok(sub) = catia::item(&products, i) {
                if let Some(found) = find_product_by_name(&sub, name) {
                    return Some(found);
                }
            }
        }
    }
    None
}

// ============================ 合规性检查 ============================

pub fn check_output_compliance_formatted(base_path: &str) -> Result<String, String> {
    let raw = check_output_compliance(base_path)?;
    if raw.is_empty() {
        Ok(String::new())
    } else {
        Ok(format_compliance_error(&raw))
    }
}

pub fn check_output_compliance(base_path: &str) -> Result<String, String> {
    let mut base = base_path.to_string();
    if !base.ends_with('\\') && !base.ends_with('/') {
        base.push('\\');
    }
    let output_path = Path::new(&base).join("output.xlsx");
    if !output_path.exists() {
        return Err("文件不存在".to_string());
    }
    check_output_inner(&output_path).map_err(|e| format!("检查出错: {e}"))
}

fn check_output_inner(output_path: &Path) -> Result<String, String> {
    let sheet = Sheet::open(output_path)?;
    let last_col = sheet.max_col();

    // 表头字典
    let mut header_dict: HashMap<String, u32> = HashMap::new();
    for col in 1..=last_col {
        let h = sheet.get(1, col);
        if !h.is_empty() {
            header_dict.insert(h.trim().to_string(), col);
        }
    }

    let required = [
        "原料1", "原料1料号", "原料2", "原料2料号", "原料3", "原料3料号", "零件图号", "料品形态", "产品分类代码", "产品料号",
    ];
    let mut missing: Vec<&str> = Vec::new();
    for h in required {
        if !header_dict.contains_key(h) {
            missing.push(h);
        }
    }
    if !missing.is_empty() {
        return Err(format!("缺少必要表头：{}", missing.join("，")));
    }

    let col = |name: &str| -> u32 { *header_dict.get(name).unwrap() };
    let col_arr: [(u32, u32); 3] = [(col("原料1"), col("原料1料号")), (col("原料2"), col("原料2料号")), (col("原料3"), col("原料3料号"))];
    let reg5 = Regex::new(r"(?i)^[A-Za-z]\d{3}-$").unwrap();
    let reg_y_code = Regex::new(r"(?i)^[A-Za-z]\d{3}-\d{4}$").unwrap();
    let reg_product_class = Regex::new(r"^\d{6}-$").unwrap();
    let reg_product_no = Regex::new(r"^\d{6}-\d{4}$").unwrap();

    let last_row = sheet.last_non_empty_row(1);
    let mut msg = String::new();
    let cell = |r: u32, c: u32| -> String { sheet.get(r, c).trim().to_string() };
    let filled = |s: &str| -> bool { !s.is_empty() && s != "-" };

    for i in 2..=last_row {
        let code_vals: [String; 3] = [cell(i, col_arr[0].1), cell(i, col_arr[1].1), cell(i, col_arr[2].1)];
        let mat_vals: [String; 3] = [cell(i, col_arr[0].0), cell(i, col_arr[1].0), cell(i, col_arr[2].0)];
        let code_filled = [filled(&code_vals[0]), filled(&code_vals[1]), filled(&code_vals[2])];
        let mat_filled = [filled(&mat_vals[0]), filled(&mat_vals[1]), filled(&mat_vals[2])];

        let part_no = cell(i, col("零件图号"));
        let part_status = cell(i, col("料品形态"));
        let product_class = cell(i, col("产品分类代码"));
        let product_no = cell(i, col("产品料号"));

        // ========== 零件信息合规性检查 ==========
        // 1. “零件图号”“料品形态”必须有值
        if !filled(&part_no) {
            msg.push_str(&format!("第{i}行零件图号（零件信息填写不完整）; "));
        }
        if !filled(&part_status) {
            msg.push_str(&format!("第{i}行料品形态（零件信息填写不完整）; "));
        }

        // 2. “产品料号”有值，“产品分类代码”可无值；“产品料号”无值，“产品分类代码”必须有值
        let product_no_filled = filled(&product_no);
        let product_class_filled = filled(&product_class);
        if !product_no_filled && !product_class_filled {
            msg.push_str(&format!("第{i}行产品分类代码（零件信息填写不完整）; "));
        }

        // 3. “产品分类代码”格式检查：6位数字+“-”
        if product_class_filled && !reg_product_class.is_match(&product_class) {
            msg.push_str(&format!("第{i}行产品分类代码（零件料号信息错误）; "));
        }
        // 4. “产品料号”格式检查：6位数字+“-”+4位数字
        if product_no_filled && !reg_product_no.is_match(&product_no) {
            msg.push_str(&format!("第{i}行产品料号（零件料号信息错误）; "));
        }

        // ========== 原料信息合规性检查 ==========
        // 1. 填写位置错误
        if (mat_filled[1] || code_filled[1]) && !(mat_filled[0] && code_filled[0]) {
            msg.push_str(&format!("第{i}行原料2（原料填写位置错误）; "));
        }
        if (mat_filled[2] || code_filled[2]) && !((mat_filled[0] && code_filled[0]) && (mat_filled[1] && code_filled[1])) {
            msg.push_str(&format!("第{i}行原料3（原料填写位置错误）; "));
        }

        // 2. 填写不完整
        for j in 0..3 {
            let code = &code_vals[j];
            if reg_y_code.is_match(code) {
                // 料号为“Y001-0001”格式，跳过填写不完整检查
                continue;
            }
            if (mat_filled[j] && !code_filled[j]) || (!mat_filled[j] && code_filled[j]) {
                msg.push_str(&format!("第{i}行原料{}（原料填写不完整）; ", j + 1));
            }
            // 料号有值时，重量必须有值（重量列假设紧跟料号列之后）
            let weight_col = col_arr[j].1 + 1;
            let weight = cell(i, weight_col);
            if code_filled[j] && !filled(&weight) {
                msg.push_str(&format!("第{i}行原料{}（原料填写不完整）; ", j + 1));
            }
        }

        // 3. 填写内容不正确
        for j in 0..3 {
            if code_filled[j] {
                let code = &code_vals[j];
                if !(reg5.is_match(code) || reg_y_code.is_match(code)) {
                    msg.push_str(&format!("第{i}行原料{}（原料料号格式错误）; ", j + 1));
                }
                if code.chars().any(|c| (c as u32) > 127) {
                    msg.push_str(&format!("第{i}行原料{}（原料料号包含全角字符）; ", j + 1));
                }
            }
        }
    }
    if msg.len() > 2 {
        msg.truncate(msg.len() - 2);
    }
    Ok(msg)
}

fn push_unique(list: &mut Vec<String>, value: &str) {
    if !list.iter().any(|x| x == value) {
        list.push(value.to_string());
    }
}

/// 将原始错误信息按类型分组去重并格式化（对应原版 FormatComplianceError）。
fn format_compliance_error(msg: &str) -> String {
    if msg.is_empty() {
        return String::new();
    }
    let mut part_info: Vec<String> = Vec::new();
    let mut part_no_info: Vec<String> = Vec::new();
    let mut format_err: Vec<String> = Vec::new();
    let mut incomplete: Vec<String> = Vec::new();
    let mut position: Vec<String> = Vec::new();
    let mut half_width: Vec<String> = Vec::new();

    for item in msg.split("; ") {
        if item.trim().is_empty() {
            continue;
        }
        let Some(open) = item.find('（') else { continue };
        let pos_info = &item[..open];
        let rest = &item[open + '（'.len_utf8()..];
        let Some(close) = rest.find('）') else { continue };
        let error_type = &rest[..close];
        match error_type {
            "零件信息填写不完整" => push_unique(&mut part_info, pos_info),
            "零件料号信息错误" => push_unique(&mut part_no_info, pos_info),
            "原料料号格式错误" => push_unique(&mut format_err, pos_info),
            "原料填写不完整" => push_unique(&mut incomplete, pos_info),
            "原料填写位置错误" => push_unique(&mut position, pos_info),
            "原料料号包含全角字符" => push_unique(&mut half_width, pos_info),
            _ => {}
        }
    }

    let mut out = String::new();
    let mut line = |label: &str, items: &[String]| {
        if !items.is_empty() {
            out.push_str(label);
            out.push('：');
            out.push_str(&items.join("；"));
            out.push_str("；\r\n");
        }
    };
    line("零件信息填写不完整", &part_info);
    line("零件料号信息错误", &part_no_info);
    line("原料料号格式错误", &format_err);
    line("原料填写不完整", &incomplete);
    line("原料填写位置错误", &position);
    line("原料料号包含全角字符", &half_width);
    out.trim_end_matches(|c| c == '\n' || c == '\r').to_string()
}

// ============================ 物料申请单：output.xlsx → application.xlsx ============================

const APP_HEADERS: [&str; 17] = [
    "过滤标识",
    "导入操作",
    "层失败原因",
    "零件名称",
    "零件图号",
    "产品分类代码",
    "产品料号",
    "料品形态",
    "原料1",
    "原料1料号",
    "原料1重量",
    "原料2",
    "原料2料号",
    "原料2重量",
    "原料3",
    "原料3料号",
    "原料3重量",
];

/// 内存表格：1 基 (row, col)。
struct Grid {
    rows: Vec<Vec<String>>,
}

impl Grid {
    fn new() -> Self {
        Grid { rows: Vec::new() }
    }
    fn set(&mut self, row: u32, col: u32, value: &str) {
        if row == 0 || col == 0 {
            return;
        }
        let r = row as usize - 1;
        let c = col as usize - 1;
        while self.rows.len() <= r {
            self.rows.push(Vec::new());
        }
        let row_vec = &mut self.rows[r];
        while row_vec.len() <= c {
            row_vec.push(String::new());
        }
        row_vec[c] = value.to_string();
    }
    fn get(&self, row: u32, col: u32) -> &str {
        if row == 0 || col == 0 {
            return "";
        }
        self.rows
            .get(row as usize - 1)
            .and_then(|r| r.get(col as usize - 1))
            .map(|s| s.as_str())
            .unwrap_or("")
    }
    fn max_row(&self) -> u32 {
        self.rows.len() as u32
    }
}

pub fn generate_application(base_path: &str) -> Result<String, String> {
    let app_path = Path::new(base_path).join("application.xlsx");
    let output_path = Path::new(base_path).join("output.xlsx");
    if !output_path.exists() {
        return Err("output.xlsx 不存在，请先导出属性。".to_string());
    }
    generate_inner(&app_path, &output_path).map_err(|e| format!("执行出错: {e}"))?;
    Ok(String::new())
}

fn app_col(name: &str) -> u32 {
    (APP_HEADERS.iter().position(|h| *h == name).unwrap() + 1) as u32
}

fn generate_inner(app_path: &Path, output_path: &Path) -> Result<(), String> {
    // 写表头（采用“更新部分代码，增加新功能”分支：含“料品形态”列）
    let mut dest = Grid::new();
    for (i, h) in APP_HEADERS.iter().enumerate() {
        dest.set(1, (i + 1) as u32, h);
    }

    // 删除已存在的 application.xlsx
    if app_path.exists() {
        std::fs::remove_file(app_path).map_err(|e| format!("删除已存在的 application.xlsx 失败：{e}"))?;
    }

    let out_sheet = Sheet::open(output_path)?;
    let out_last_col = out_sheet.max_col();
    let out_last_row = out_sheet.last_non_empty_row(1);
    let mut out_header: HashMap<String, u32> = HashMap::new();
    for i in 1..=out_last_col {
        let h = out_sheet.get(1, i);
        let h = h.trim();
        if !h.is_empty() {
            out_header.insert(h.to_string(), i);
        }
    }

    let reg_prod_code = Regex::new(r"^\d{6}-$").unwrap();
    let reg_material_no = Regex::new(r"^\d{6}-\d{4}$").unwrap();
    let out_cell_trim = |row: u32, name: &str| -> String {
        match out_header.get(name) {
            Some(&c) => out_sheet.get(row, c).trim().to_string(),
            None => String::new(),
        }
    };

    let mut write_row: u32 = 2;
    let mut app_parts: HashSet<String> = HashSet::new();
    for i in 2..=out_last_row {
        let prod_code = out_cell_trim(i, "产品分类代码");
        let part_no = out_cell_trim(i, "零件图号");
        let material_no = out_cell_trim(i, "产品料号");
        let _material_type = out_cell_trim(i, "料品形态");
        if !prod_code.is_empty() && reg_prod_code.is_match(&prod_code) {
            if !app_parts.contains(&part_no) && !part_no.is_empty() {
                for (idx, field) in APP_HEADERS.iter().enumerate() {
                    let value = match out_header.get(*field) {
                        Some(&oc) => out_sheet.get(i, oc),
                        None => String::new(),
                    };
                    dest.set(write_row, (idx + 1) as u32, &value);
                }
                app_parts.insert(part_no);
                write_row += 1;
            }
        } else if prod_code.is_empty() && !material_no.is_empty() && reg_material_no.is_match(&material_no) {
            // 忽略
        }
    }

    // 原料为 Y 码时，追加原料本身作为自定义零件行
    let y_reg = Regex::new(r"(?i)^[A-Za-z]\d{3}-$").unwrap();
    let col_part_name = app_col("零件名称");
    let col_part_no = app_col("零件图号");
    let col_prod_code = app_col("产品分类代码");
    let pairs: [(u32, u32); 3] = [
        (app_col("原料1"), app_col("原料1料号")),
        (app_col("原料2"), app_col("原料2料号")),
        (app_col("原料3"), app_col("原料3料号")),
    ];
    let mut raw_names: HashSet<String> = HashSet::new();
    let total_cols = APP_HEADERS.len() as u32;
    let mut r: u32 = 2;
    while r < write_row {
        for &(name_col, no_col) in &pairs {
            let v = dest.get(r, name_col).trim().to_string();
            let vno = dest.get(r, no_col).trim().to_string();
            if !vno.is_empty() && y_reg.is_match(&vno) && !v.is_empty() && !raw_names.contains(&v) {
                // 与原版一致：在写入位置（write_row）清空整行后写入三列
                for c in 1..=total_cols {
                    dest.set(write_row, c, "");
                }
                dest.set(write_row, col_part_name, &v);
                dest.set(write_row, col_part_no, &v);
                dest.set(write_row, col_prod_code, &vno);
                write_row += 1;
                raw_names.insert(v);
            }
        }
        r += 1;
    }

    // 写出工作簿
    let mut workbook = Workbook::new();
    let worksheet = workbook.add_worksheet();
    let max_row = dest.max_row();
    for row in 1..=max_row {
        for col in 1..=total_cols {
            let v = dest.get(row, col);
            if !v.is_empty() {
                worksheet.write_string(row - 1, (col - 1) as u16, v).map_err(xlsx_err)?;
            }
        }
    }
    worksheet.autofit();
    workbook.save(app_path).map_err(xlsx_err)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_grouped_errors_like_original() {
        let raw = "第2行零件图号（零件信息填写不完整）; 第2行料品形态（零件信息填写不完整）; 第3行零件图号（零件信息填写不完整）; 第2行原料1（原料料号格式错误）; 第2行原料2（原料填写位置错误）; ";
        let out = format_compliance_error(raw);
        assert_eq!(
            out,
            "零件信息填写不完整：第2行零件图号；第2行料品形态；第3行零件图号；\r\n原料料号格式错误：第2行原料1；\r\n原料填写位置错误：第2行原料2；"
        );
    }

    #[test]
    fn formats_empty_error_message() {
        assert_eq!(format_compliance_error(""), "");
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("pdm_com_test_{}_{}_{}", tag, std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_output_xlsx(path: &Path, rows: &[Vec<&str>]) {
        let headers = [
            "零件名称", "零件图号", "产品分类代码", "产品料号", "料品形态", "原料1", "原料1料号", "原料1重量", "原料2", "原料2料号",
            "原料2重量", "原料3", "原料3料号", "原料3重量",
        ];
        let mut wb = Workbook::new();
        let ws = wb.add_worksheet();
        for (c, h) in headers.iter().enumerate() {
            ws.write_string(0, c as u16, *h).unwrap();
        }
        for (r, row) in rows.iter().enumerate() {
            for (c, v) in row.iter().enumerate() {
                if !v.is_empty() {
                    ws.write_string((r + 1) as u32, c as u16, *v).unwrap();
                }
            }
        }
        wb.save(path).unwrap();
    }

    fn read_xlsx(path: &Path) -> Sheet {
        Sheet::open(path).unwrap()
    }

    #[test]
    fn compliance_check_and_generate_application_end_to_end() {
        let dir = temp_dir("e2e");
        let valid_row: Vec<&str> = vec![
            "总成A", "654321-", "123456-", "123456-0001", "自制件", "钢板", "A123-", "1.5", "螺丝", "B456-", "0.5", "油漆", "C789-", "2",
        ];
        // 仅有合法数据时：检查通过
        write_output_xlsx(&dir.join("output.xlsx"), &[valid_row.clone()]);
        assert_eq!(check_output_compliance(&dir.to_string_lossy()).unwrap(), "");
        assert_eq!(check_output_compliance_formatted(&dir.to_string_lossy()).unwrap(), "");

        // 物料申请单：表头 17 列（含“料品形态”），首行按列复制，3 个原料按 Y 码规则各追加一行
        let generated = generate_application(&dir.to_string_lossy());
        assert_eq!(generated, Ok(String::new()));
        let app = read_xlsx(&dir.join("application.xlsx"));
        for (i, h) in APP_HEADERS.iter().enumerate() {
            assert_eq!(app.get(1, i as u32 + 1), *h, "表头第 {} 列", i + 1);
        }
        // 数据首行（第 2 行）
        assert_eq!(app.get(2, 4), "总成A");
        assert_eq!(app.get(2, 5), "654321-");
        assert_eq!(app.get(2, 6), "123456-");
        assert_eq!(app.get(2, 7), "123456-0001");
        assert_eq!(app.get(2, 8), "自制件");
        assert_eq!(app.get(2, 9), "钢板");
        assert_eq!(app.get(2, 10), "A123-");
        assert_eq!(app.get(2, 11), "1.5");
        assert_eq!(app.get(2, 12), "螺丝");
        assert_eq!(app.get(2, 13), "B456-");
        assert_eq!(app.get(2, 14), "0.5");
        assert_eq!(app.get(2, 15), "油漆");
        assert_eq!(app.get(2, 16), "C789-");
        assert_eq!(app.get(2, 17), "2");
        // 追加的原料行（第 3~5 行）：零件名称/零件图号=原料名，产品分类代码=原料料号
        let names = ["钢板", "螺丝", "油漆"];
        let codes = ["A123-", "B456-", "C789-"];
        for k in 0..3 {
            let row = 3 + k as u32;
            assert_eq!(app.get(row, 4), names[k]);
            assert_eq!(app.get(row, 5), names[k]);
            assert_eq!(app.get(row, 6), codes[k]);
            assert_eq!(app.get(row, 8), "");
        }
        assert_eq!(app.max_row(), 5);

        // 非法数据：逐项报错并分组
        let bad_row: Vec<&str> = vec![
            "总成B", "234567-", "12345-", "123456-00012", "", "钢板", "", "", "", "", "", "", "", "",
        ];
        write_output_xlsx(&dir.join("output.xlsx"), &[valid_row, bad_row]);
        let raw = check_output_compliance(&dir.to_string_lossy()).unwrap();
        assert_eq!(
            raw,
            "第3行料品形态（零件信息填写不完整）; 第3行产品分类代码（零件料号信息错误）; 第3行产品料号（零件料号信息错误）; 第3行原料1（原料填写不完整）"
        );
        let formatted = check_output_compliance_formatted(&dir.to_string_lossy()).unwrap();
        assert_eq!(
            formatted,
            "零件信息填写不完整：第3行料品形态；\r\n零件料号信息错误：第3行产品分类代码；第3行产品料号；\r\n原料填写不完整：第3行原料1；"
        );

        // 缺少 output.xlsx
        let empty_dir = temp_dir("empty");
        assert_eq!(check_output_compliance(&empty_dir.to_string_lossy()), Err("文件不存在".to_string()));
        assert_eq!(
            generate_application(&empty_dir.to_string_lossy()),
            Err("output.xlsx 不存在，请先导出属性。".to_string())
        );
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&empty_dir);
    }

    #[test]
    fn compliance_reports_missing_headers() {
        let dir = temp_dir("headers");
        let mut wb = Workbook::new();
        let ws = wb.add_worksheet();
        ws.write_string(0, 0, "零件名称").unwrap();
        ws.write_string(0, 1, "零件图号").unwrap();
        wb.save(&dir.join("output.xlsx")).unwrap();
        let err = check_output_compliance(&dir.to_string_lossy()).unwrap_err();
        assert!(err.starts_with("检查出错: 缺少必要表头："), "实际：{err}");
        for h in ["原料1", "原料1料号", "原料2", "原料2料号", "原料3", "原料3料号", "料品形态", "产品分类代码", "产品料号"] {
            assert!(err.contains(h), "缺少 {h} 应被报告：{err}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
