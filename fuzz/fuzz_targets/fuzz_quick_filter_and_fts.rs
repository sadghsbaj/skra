#![no_main]

use libfuzzer_sys::fuzz_target;
use skra_model::{
    ApiName, CatalogSnapshot, ColumnConstraints, ColumnDef, ColumnId, DisplayName, FieldType,
    IsoDate, Locale, QueryContext, SchemaVersion, SelectOption, TableDef, TableId, TypeConfig,
};
use skra_query::{encode_fts_match, parse_quick_filter};

fuzz_target!(|data: &[u8]| {
    let Ok(input) = core::str::from_utf8(data) else {
        return;
    };

    let tid = TableId::from_bytes([1u8; 16]);
    let c_status = ColumnId::from_bytes([2u8; 16]);
    let c_amount = ColumnId::from_bytes([3u8; 16]);
    let c_due = ColumnId::from_bytes([4u8; 16]);
    let c_text = ColumnId::from_bytes([5u8; 16]);

    let Ok(tbl_api) = ApiName::new("invoices") else {
        return;
    };
    let Ok(tbl_disp) = DisplayName::new("Rechnungen") else {
        return;
    };
    let Ok(c1_api) = ApiName::new("status") else {
        return;
    };
    let Ok(c1_disp) = DisplayName::new("Status") else {
        return;
    };
    let Ok(c2_api) = ApiName::new("amount") else {
        return;
    };
    let Ok(c2_disp) = DisplayName::new("Betrag") else {
        return;
    };
    let Ok(c3_api) = ApiName::new("due_date") else {
        return;
    };
    let Ok(c3_disp) = DisplayName::new("Fällig") else {
        return;
    };
    let Ok(c4_api) = ApiName::new("title") else {
        return;
    };
    let Ok(c4_disp) = DisplayName::new("Titel") else {
        return;
    };

    let catalog = CatalogSnapshot {
        schema_version: SchemaVersion(1),
        tables: vec![TableDef {
            id: tid,
            physical_name: tid.physical_name(),
            api_name: tbl_api,
            display_name: tbl_disp,
            description: String::new(),
            sort_order: 0,
            created_at: 0,
            updated_at: 0,
            archived_at: None,
        }],
        columns: vec![
            ColumnDef {
                id: c_status,
                table_id: tid,
                physical_name: c_status.physical_name(),
                api_name: c1_api,
                display_name: c1_disp,
                field_type: FieldType::SingleSelect,
                type_config: TypeConfig {
                    select_options: vec![SelectOption {
                        id: "open".to_owned(),
                        label: "Offen".to_owned(),
                        color_token: None,
                    }],
                    ..TypeConfig::default()
                },
                constraints: ColumnConstraints::default(),
                default_value: None,
                sort_order: 0,
                created_at: 0,
                updated_at: 0,
                archived_at: None,
            },
            ColumnDef {
                id: c_amount,
                table_id: tid,
                physical_name: c_amount.physical_name(),
                api_name: c2_api,
                display_name: c2_disp,
                field_type: FieldType::Decimal,
                type_config: TypeConfig {
                    decimal_scale: 2,
                    ..TypeConfig::default()
                },
                constraints: ColumnConstraints::default(),
                default_value: None,
                sort_order: 1,
                created_at: 0,
                updated_at: 0,
                archived_at: None,
            },
            ColumnDef {
                id: c_due,
                table_id: tid,
                physical_name: c_due.physical_name(),
                api_name: c3_api,
                display_name: c3_disp,
                field_type: FieldType::Date,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
                sort_order: 2,
                created_at: 0,
                updated_at: 0,
                archived_at: None,
            },
            ColumnDef {
                id: c_text,
                table_id: tid,
                physical_name: c_text.physical_name(),
                api_name: c4_api,
                display_name: c4_disp,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
                sort_order: 3,
                created_at: 0,
                updated_at: 0,
                archived_at: None,
            },
        ],
        relations: vec![],
        scripts: vec![],
    };

    let Ok(today) = IsoDate::new(2026, 12, 29) else {
        return;
    };

    for locale in [Locale::De, Locale::En] {
        let ctx = QueryContext::new(0, today, 60, locale);
        let parsed = parse_quick_filter(&catalog, tid, input, &ctx);
        for span in &parsed.spans {
            assert!(span.start <= span.end);
            assert!(span.end <= input.len());
            assert!(input.is_char_boundary(span.start));
            assert!(input.is_char_boundary(span.end));
        }
    }

    let _ = encode_fts_match(input, Some(tid));
    let _ = encode_fts_match(input, None);
});
