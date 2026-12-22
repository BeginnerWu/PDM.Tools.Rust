//! 三个 CATIA 交互组件（CatiaPartToProduct / CatiaInitProperties / CatiaAddProperties）。
//! 通过 IDispatch 晚绑定操作运行中的 CATIA，无需编译期类型库。

use crate::catia::{self, DocKind};
use pdm_automation::{Arg, Dispatch};

const ACTIVE_FAIL: &str = "COM连接失败！错误代码：-2147221021，请确保CATIA已经启动并且正在运行。";

fn docs_of(catia: &Dispatch) -> Result<Dispatch, String> {
    catia::get_disp(catia, "Documents")
}

fn documents_count(catia: &Dispatch) -> Result<i32, String> {
    let docs = docs_of(catia)?;
    catia::get_int(&docs, "Count")
}

fn active_document(catia: &Dispatch) -> Result<Dispatch, String> {
    catia::get_disp(catia, "ActiveDocument")
}

// ============================ 1. CatiaPartToProduct ============================

pub fn part_to_product() -> Result<(), String> {
    pdm_automation::trace("catia part_to_product begin");
    let _doc_trace = catia::ActiveDocTrace::new("part_to_product");
    struct ExitGuard;
    impl Drop for ExitGuard {
        fn drop(&mut self) {
            pdm_automation::trace("catia part_to_product exit (locals dropped)");
        }
    }
    let _exit = ExitGuard;
    // 使用 Windows API 获取已运行的 CATIA 实例；失败时与原版一样给出包装后的错误
    let catia = match catia::active_catia() {
        Ok(c) => c,
        Err(e) => {
            return Err(format!("无法连接到CATIA！请确保CATIA已经启动并且正在运行。错误详情：{e}"));
        }
    };

    let doc_count = documents_count(&catia)?;
    pdm_automation::trace(&format!("catia docs={doc_count}"));
    if doc_count == 0 {
        return Err("请在CATIA中打开一个文档！".to_string());
    }
    let active = active_document(&catia)?;
    pdm_automation::trace(&format!("catia active doc={}", catia::get_str(&active, "Name").unwrap_or_default()));
    if catia::doc_kind(&active) != DocKind::Part {
        return Err("请激活一个Part文档！".to_string());
    }
    let part_doc = active;
    let part = catia::get_disp(&part_doc, "Part")?;

    // PartDocument.Product.PartNumber → 新的 ProductDocument
    let part_doc_product = catia::get_disp(&part_doc, "Product")?;
    let base_pn = catia::get_str(&part_doc_product, "PartNumber")?;
    pdm_automation::trace(&format!("catia base_pn={base_pn}"));

    let docs = docs_of(&catia)?;
    let product_doc = match catia::call(&docs, "Add", &[Arg::Str("Product".to_string())])? {
        Arg::Dispatch(d) => d,
        other => return Err(format!("创建 Product 文档失败（{}）", other.string())),
    };
    let product_doc_product = catia::get_disp(&product_doc, "Product")?;
    catia::put(&product_doc_product, "PartNumber", Arg::Str(base_pn.clone()))?;
    pdm_automation::trace("catia new product doc created");

    // 处理 Body 重名
    let bodies = catia::get_disp(&part, "Bodies")?;
    let count = catia::get_int(&bodies, "Count")?;
    pdm_automation::trace(&format!("catia bodies count={count}"));
    let mut m = 1;
    for j in 1..=count - 1 {
        for k in (j + 1)..=count {
            let name_j = catia::get_str(&catia::item(&bodies, j)?, "Name")?;
            let body_k = catia::item(&bodies, k)?;
            let name_k = catia::get_str(&body_k, "Name")?;
            if name_k == name_j {
                catia::put(&body_k, "Name", Arg::Str(format!("{name_j}_Rename_0{m}")))?;
                m += 1;
            }
        }
        m = 1;
    }

    pdm_automation::trace("catia body rename done");
    // 逐个复制 Body 到新 Product 文档的零件中
    for i in 1..=count {
        pdm_automation::trace(&format!("catia loop {i}/{count} start"));
        let selection = catia::get_disp(&part_doc, "Selection")?;
        catia::call_unit(&selection, "Clear", &[])?;
        let body = catia::item(&bodies, i)?;
        catia::call_unit(&selection, "Add", &[Arg::Dispatch(body.clone())])?;
        catia::call_unit(&selection, "Copy", &[])?;
        catia::call_unit(&selection, "Clear", &[])?;

        let final_product_pn = format!("{base_pn}-{i:02}");
        let product_doc_product = catia::get_disp(&product_doc, "Product")?;
        let products = catia::get_disp(&product_doc_product, "Products")?;
        let o_product = match catia::call(
            &products,
            "AddNewComponent",
            &[Arg::Str("Part".to_string()), Arg::Str(final_product_pn)],
        )? {
            Arg::Dispatch(d) => d,
            other => return Err(format!("AddNewComponent 未返回 Product（{}）", other.string())),
        };
        catia::put(&o_product, "Name", Arg::Str(catia::get_str(&body, "Name")?))?;

        let prod_selection = catia::get_disp(&product_doc, "Selection")?;
        catia::call_unit(&prod_selection, "Clear", &[])?;

        let products = catia::get_disp(&product_doc_product, "Products")?;
        let item_i = catia::item(&products, i)?;
        let ref_product = catia::get_disp(&item_i, "ReferenceProduct")?;
        let parent_obj = catia::get_disp(&ref_product, "Parent")?;
        // 原版：if (parentObj is PartDocument parentPartDoc) parentPart = parentPartDoc.Part;
        if catia::doc_kind(&parent_obj) == DocKind::Part {
            let parent_part = catia::get_disp(&parent_obj, "Part")?;
            catia::call_unit(&prod_selection, "Add", &[Arg::Dispatch(parent_part.clone())])?;
            catia::call_unit(&prod_selection, "PasteSpecial", &[Arg::Str("CATPrtResultWithOutLink".to_string())])?;
            catia::call_unit(&prod_selection, "Clear", &[])?;
            catia::call_unit(&parent_part, "Update", &[])?;
        }
        pdm_automation::trace(&format!("catia loop {i}/{count} end"));
    }
    pdm_automation::trace("catia part_to_product returning Ok");
    Ok(())
}

// ============================ 2. CatiaInitProperties ============================

pub fn init_properties() -> Result<(), String> {
    let _doc_trace = catia::ActiveDocTrace::new("init_properties");
    let catia = match catia::active_catia() {
        Ok(c) => c,
        Err(_) => return Err(ACTIVE_FAIL.to_string()),
    };
    if documents_count(&catia)? == 0 {
        return Err("请在CATIA中打开一个文档！".to_string());
    }
    let active = active_document(&catia)?;
    match catia::doc_kind(&active) {
        DocKind::Product => {
            let root = catia::get_disp(&active, "Product")?;
            remove_all_user_properties(&root);
            Ok(())
        }
        DocKind::Part => {
            remove_all_part_user_properties(&active);
            Ok(())
        }
        DocKind::Other => Err("当前文档不是产品文档（ProductDocument）或零件文档（PartDocument）类型！".to_string()),
    }
}

/// 循环删除自定义属性集合中的全部属性（带防死循环保护）。
fn remove_props_loop(o_user_props: &Dispatch) -> Result<(), String> {
    let mut guard = catia::get_int(o_user_props, "Count").unwrap_or(0) + 1;
    loop {
        let count = catia::get_int(o_user_props, "Count")?;
        if count <= 0 || guard <= 0 {
            break;
        }
        guard -= 1;
        let item = catia::item(o_user_props, 1)?;
        let name = catia::get_str(&item, "Name")?;
        catia::call_unit(o_user_props, "Remove", &[Arg::Str(name)])?;
    }
    Ok(())
}

/// 递归清空产品及子产品的自定义属性（原版整段 try/catch 吞掉错误）。
fn remove_all_user_properties(product: &Dispatch) {
    let _ = (|| -> Result<(), String> {
        if let Some(ref_prod) = catia::get_opt(product, "ReferenceProduct") {
            if let Some(o_user_props) = catia::get_opt(&ref_prod, "UserRefProperties") {
                remove_props_loop(&o_user_props)?;
            }
        }
        if let Some(products) = catia::get_opt(product, "Products") {
            let count = catia::get_int(&products, "Count")?;
            for i in 1..=count {
                let sub = catia::item(&products, i)?;
                remove_all_user_properties(&sub);
            }
        }
        Ok(())
    })();
}

fn remove_all_part_user_properties(part_doc: &Dispatch) {
    let _ = (|| -> Result<(), String> {
        let part = catia::get_disp(part_doc, "Part")?;
        let part_name = catia::get_str(&part, "Name")?;
        let product1 = match catia::call(part_doc, "GetItem", &[Arg::Str(part_name)])? {
            Arg::Dispatch(d) => d,
            other => return Err(format!("GetItem 未返回对象（{}）", other.string())),
        };
        let o_user_props = catia::get_disp(&product1, "UserRefProperties")?;
        remove_props_loop(&o_user_props)?;
        Ok(())
    })();
}

// ============================ 3. CatiaAddProperties ============================

pub const MAT_PROPS: [&str; 9] = [
    "原料1", "原料1料号", "原料1重量", "原料2", "原料2料号", "原料2重量", "原料3", "原料3料号", "原料3重量",
];

fn property_exists(props: &Dispatch, prop_name: &str) -> bool {
    let Ok(count) = catia::get_int(props, "Count") else {
        return false;
    };
    for i in 1..=count {
        let Ok(item) = catia::item(props, i) else {
            return false;
        };
        let Ok(name) = catia::get_str(&item, "Name") else {
            return false;
        };
        if name == prop_name {
            return true;
        }
    }
    false
}

fn ensure_create_string(props: &Dispatch, name: &str, default_value: &str) -> Result<(), String> {
    if !property_exists(props, name) {
        catia::call_unit(
            props,
            "CreateString",
            &[Arg::Str(name.to_string()), Arg::Str(default_value.to_string())],
        )?;
    }
    Ok(())
}

pub fn add_properties(props: &[String]) -> Result<(), String> {
    let _doc_trace = catia::ActiveDocTrace::new("add_properties");
    let catia = match catia::active_catia() {
        Ok(c) => c,
        Err(_) => return Err("请先启动CATIA软件！".to_string()),
    };
    if documents_count(&catia)? == 0 {
        return Err("请在CATIA中打开一个文档！".to_string());
    }
    let active = active_document(&catia)?;
    match catia::doc_kind(&active) {
        DocKind::Product => {
            let root = catia::get_disp(&active, "Product")?;
            // 只判断主产品
            let ref_prod = catia::get_disp(&root, "ReferenceProduct")?;
            let user_props = catia::get_disp(&ref_prod, "UserRefProperties")?;
            if catia::get_int(&user_props, "Count")? > 0 {
                return Err("请勿重复添加！".to_string());
            }
            process_product(&root, props);
            Ok(())
        }
        DocKind::Part => process_part_with_check(&active, props),
        DocKind::Other => Err("请激活一个Product或Part文档！".to_string()),
    }
}

/// Part 文档：先检查是否已有属性，再创建（错误信息按原版逐层包装）。
fn process_part_with_check(part_doc: &Dispatch, props: &[String]) -> Result<(), String> {
    let inner = (|| -> Result<(), String> {
        let part = catia::get_disp(part_doc, "Part")?;
        let part_name = catia::get_str(&part, "Name")?;
        let product1 = match part_doc.call_or_get("GetItem", &[Arg::Str(part_name)])? {
            Arg::Dispatch(d) => d,
            other => return Err(format!("GetItem 未返回对象（{}）", other.string())),
        };
        let o_user_props = catia::get_disp(&product1, "UserRefProperties")?;
        if catia::get_int(&o_user_props, "Count")? > 0 {
            return Err("属性已存在，无需重复添加。".to_string());
        }
        create_part_properties(&product1, props)?;
        Ok(())
    })();
    inner.map_err(|e| format!("处理Part文档时出错: {e}"))
}

fn create_part_properties(product1: &Dispatch, props: &[String]) -> Result<(), String> {
    let inner = (|| -> Result<(), String> {
        let o_user_props = catia::get_disp(product1, "UserRefProperties")?;
        // 1. 零件名称（Part 文档默认空串）
        if !property_exists(&o_user_props, "零件名称") {
            catia::call_unit(
                &o_user_props,
                "CreateString",
                &[Arg::Str("零件名称".to_string()), Arg::Str(String::new())],
            )?;
        } else {
            let param = catia::item_by_name(&o_user_props, "零件名称")?;
            catia::set_param_string(&param, "")?;
        }

        // Part 的 Definition 获取失败时按空串处理
        let definition = catia::get_str(product1, "Definition").unwrap_or_default();

        // 2. 标准件：规格
        if definition == "标准件" && !property_exists(&o_user_props, "规格") {
            catia::call_unit(&o_user_props, "CreateString", &[Arg::Str("规格".to_string()), Arg::Str(String::new())])?;
        }

        // 3. 动态添加其它属性（排除已添加的属性）
        let mut added: Vec<String> = vec!["零件名称".to_string(), "规格".to_string()];
        for p in props {
            let prop_name = p.trim();
            if !prop_name.is_empty() && !added.iter().any(|a| a == prop_name) {
                if !property_exists(&o_user_props, prop_name) {
                    catia::call_unit(
                        &o_user_props,
                        "CreateString",
                        &[Arg::Str(prop_name.to_string()), Arg::Str(String::new())],
                    )?;
                }
                added.push(prop_name.to_string());
            }
        }

        // 4/5. 注塑 / 委外注塑：生产目的、BOM类型 + 原材料属性
        if definition == "注塑" || definition == "委外注塑" {
            let (purpose, bom) = if definition == "注塑" { ("主制造", "自制") } else { ("委外", "委外") };
            ensure_create_string(&o_user_props, "生产目的", purpose)?;
            ensure_create_string(&o_user_props, "BOM类型", bom)?;
            for mat in MAT_PROPS {
                ensure_create_string(&o_user_props, mat, "")?;
            }
        }
        Ok(())
    })();
    inner.map_err(|e| format!("创建Part属性时出错: {e}"))
}

/// Product 文档：递归处理（原版 ProcessProduct 整段 try/catch 吞掉错误）。
fn process_product(current: &Dispatch, props: &[String]) {
    let _ = (|| -> Result<(), String> {
        create_product_properties(current, props)?;
        if let Some(products) = catia::get_opt(current, "Products") {
            let count = catia::get_int(&products, "Count")?;
            for i in 1..=count {
                let sub = catia::item(&products, i)?;
                process_product(&sub, props);
            }
        }
        Ok(())
    })();
}

fn create_product_properties(product: &Dispatch, props: &[String]) -> Result<(), String> {
    let ref_prod = catia::get_disp(product, "ReferenceProduct")?;
    let o_user_props = catia::get_disp(&ref_prod, "UserRefProperties")?;
    let prod_name = catia::get_str(product, "Name")?;

    // 1. 零件名称
    if !property_exists(&o_user_props, "零件名称") {
        catia::call_unit(
            &o_user_props,
            "CreateString",
            &[Arg::Str("零件名称".to_string()), Arg::Str(prod_name.clone())],
        )?;
    } else {
        let param = catia::item_by_name(&o_user_props, "零件名称")?;
        catia::set_param_string(&param, &prod_name)?;
    }

    let definition = catia::get_str(product, "Definition")?;

    // 2. 标准件：规格
    if definition == "标准件" && !property_exists(&o_user_props, "规格") {
        catia::call_unit(&o_user_props, "CreateString", &[Arg::Str("规格".to_string()), Arg::Str(String::new())])?;
    }

    // 3. 动态添加其它属性
    let mut added: Vec<String> = vec!["零件名称".to_string(), "规格".to_string()];
    for p in props {
        let prop_name = p.trim();
        if !prop_name.is_empty() && !added.iter().any(|a| a == prop_name) {
            if !property_exists(&o_user_props, prop_name) {
                catia::call_unit(
                    &o_user_props,
                    "CreateString",
                    &[Arg::Str(prop_name.to_string()), Arg::Str(String::new())],
                )?;
            }
            added.push(prop_name.to_string());
        }
    }

    // 4/5. 注塑 / 委外注塑
    if definition == "注塑" || definition == "委外注塑" {
        let (purpose, bom) = if definition == "注塑" { ("主制造", "自制") } else { ("委外", "委外") };
        ensure_create_string(&o_user_props, "生产目的", purpose)?;
        ensure_create_string(&o_user_props, "BOM类型", bom)?;
        for mat in MAT_PROPS {
            ensure_create_string(&o_user_props, mat, "")?;
        }
    }
    // 6. 总成（采用“更新部分代码，增加新功能”分支）
    else if definition == "总成" {
        ensure_create_string(&o_user_props, "子项-虚拟件", "否")?;
        ensure_create_string(&o_user_props, "生产目的", "主制造")?;
        ensure_create_string(&o_user_props, "BOM类型", "自制")?;
    }
    Ok(())
}
