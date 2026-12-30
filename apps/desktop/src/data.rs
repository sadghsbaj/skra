//! Real Skra SQLite database fixture for the M5 GPUI Go/No-Go Spike.
//!
//! Creates an authentic Skra v5 bundle with a physical table (`orders`), bulk-seeds
//! 100,000 realistic rows (including German Umlauts for IME/UTF-8 verification), runs
//! real `skra-query` aggregate queries, and builds `skra-render::ChartScene` vector charts.

use std::sync::Arc;
use std::time::{Duration, Instant};

use rusqlite::{Connection, OpenFlags, params};
use skra_model::{
    AggregateFunc, ApiName, ChartConfig, ChartKind, ColumnConstraints, ColumnId, ColumnRef,
    ColumnSpec, Command, DisplayName, FieldType, Locale, SchemaOp, TableId, TypeConfig,
};
use skra_render::{ChartData, ChartDataPoint, ChartScene, ChartSeriesData, build_chart_scene};
use skra_storage::{CreateConfig, Database};
use tempfile::TempDir;
use uuid::Uuid;

/// Default row count for the 100k-row virtual scrolling & query benchmark.
pub const DEFAULT_SPIKE_ROWS: usize = 100_000;

/// Lightweight materialized row projected from SQLite for instant virtual-table rendering.
#[derive(Clone, Debug)]
pub struct OrderRow {
    pub order_no: u64,
    pub customer: String,
    pub city: String,
    pub status: &'static str,
    pub quarter: &'static str,
    pub amount_cents: i64,
}

/// Live database + pre-computed metrics for the Spike UI.
pub struct SpikeStore {
    _temp_dir: TempDir,
    pub db: Arc<Database>,
    pub table_id: TableId,
    pub col_order_no: ColumnId,
    pub col_customer: ColumnId,
    pub col_city: ColumnId,
    pub col_status: ColumnId,
    pub col_amount: ColumnId,
    pub total_rows: usize,
    pub seed_duration: Duration,
    pub query_duration: Duration,
    pub rows: Vec<OrderRow>,
    pub total_revenue_eur: f64,
    pub bar_chart: ChartScene,
    pub line_chart: ChartScene,
}

const CITIES: [&str; 8] = [
    "München",
    "Zürich",
    "Köln",
    "Düsseldorf",
    "Nürnberg",
    "Göttingen",
    "Würzburg",
    "Hamburg",
];

const CUSTOMERS: [&str; 8] = [
    "Müller Maschinenbau GmbH",
    "Schröder & Söhne AG",
    "Bäcker Logistik",
    "Kühn Feinmechanik",
    "Österreich Solar KG",
    "Gärtner Werkzeuge",
    "Lüneburg Handel",
    "Nordlicht Systems",
];

const STATUSES: [&str; 4] = ["Bezahlt", "Offen", "In Prüfung", "Überfällig"];
const QUARTERS: [&str; 6] = ["Q1", "Q2", "Q3", "Q4", "Q5", "Q6"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortCol {
    OrderNo,
    Customer,
    City,
    Status,
    Amount,
}

impl SpikeStore {
    /// Creates a temporary real Skra bundle, seeds `row_count` orders inside SQLite,
    /// executes live aggregate queries, and builds the `skra-render` vector charts.
    ///
    /// # Errors
    /// Returns an error string if bundle creation, SQLite seeding, or chart generation fails.
    pub fn create_seeded(row_count: usize) -> Result<Self, String> {
        let seed_start = Instant::now();
        let temp_dir = TempDir::new().map_err(|e| format!("tempdir failed: {e}"))?;
        let bundle_path = temp_dir.path().join("skra-spike-bundle");

        let mut cfg = CreateConfig::new("Skra GPUI Spike");
        "de-DE".clone_into(&mut cfg.default_locale);
        let db = Database::create(&bundle_path, &cfg)
            .map_err(|e| format!("Database::create failed: {e}"))?;

        let schema = create_orders_schema(&db)?;
        bulk_seed_orders(&bundle_path.join("data.sqlite"), schema, row_count)?;
        let seed_duration = seed_start.elapsed();

        let query_start = Instant::now();
        let loaded = load_orders_and_city_totals(&db, schema, row_count)?;
        let query_duration = query_start.elapsed();

        let bar_chart = build_city_bar_chart(
            schema.table_id,
            schema.col_city,
            schema.col_amount,
            &loaded.city_totals,
        )?;
        let line_chart =
            build_quarter_line_chart(schema.table_id, schema.col_amount, &loaded.rows)?;

        #[allow(clippy::cast_precision_loss)]
        let total_revenue_eur = (loaded.total_revenue_cents as f64) / 100.0;

        Ok(Self {
            _temp_dir: temp_dir,
            db: Arc::new(db),
            table_id: schema.table_id,
            col_order_no: schema.col_order_no,
            col_customer: schema.col_customer,
            col_city: schema.col_city,
            col_status: schema.col_status,
            col_amount: schema.col_amount,
            total_rows: loaded.rows.len(),
            seed_duration,
            query_duration,
            rows: loaded.rows,
            total_revenue_eur,
            bar_chart,
            line_chart,
        })
    }

    /// Filters and sorts row indices in-memory (microseconds for 100k rows) and returns
    /// matching indices, summed revenue in EUR, and elapsed duration.
    #[must_use]
    pub fn filter_and_sort(
        &self,
        needle: &str,
        sort_col: SortCol,
        descending: bool,
    ) -> (Vec<usize>, f64, Duration) {
        let start = Instant::now();
        let needle_lower = needle.trim().to_lowercase();
        let mut indices = Vec::with_capacity(if needle_lower.is_empty() {
            self.rows.len()
        } else {
            self.rows.len() / 4
        });
        let mut sum_cents: i64 = 0;

        for (ix, row) in self.rows.iter().enumerate() {
            let matches = needle_lower.is_empty()
                || row.city.to_lowercase().contains(&needle_lower)
                || row.customer.to_lowercase().contains(&needle_lower)
                || row.status.to_lowercase().contains(&needle_lower)
                || row.order_no.to_string().contains(&needle_lower);
            if matches {
                indices.push(ix);
                sum_cents = sum_cents.saturating_add(row.amount_cents);
            }
        }

        indices.sort_unstable_by(|&a, &b| {
            let ra = &self.rows[a];
            let rb = &self.rows[b];
            let ord = match sort_col {
                SortCol::OrderNo => ra.order_no.cmp(&rb.order_no),
                SortCol::Customer => ra.customer.cmp(&rb.customer),
                SortCol::City => ra.city.cmp(&rb.city),
                SortCol::Status => ra.status.cmp(rb.status),
                SortCol::Amount => ra.amount_cents.cmp(&rb.amount_cents),
            };
            if descending { ord.reverse() } else { ord }
        });

        #[allow(clippy::cast_precision_loss)]
        let rev_eur = (sum_cents as f64) / 100.0;
        (indices, rev_eur, start.elapsed())
    }
}

#[derive(Clone, Copy)]
struct OrdersSchema {
    table_id: TableId,
    col_order_no: ColumnId,
    col_customer: ColumnId,
    col_city: ColumnId,
    col_status: ColumnId,
    col_amount: ColumnId,
}

fn create_orders_schema(db: &Database) -> Result<OrdersSchema, String> {
    let schema = OrdersSchema {
        table_id: TableId::new_v7(),
        col_order_no: ColumnId::new_v7(),
        col_customer: ColumnId::new_v7(),
        col_city: ColumnId::new_v7(),
        col_status: ColumnId::new_v7(),
        col_amount: ColumnId::new_v7(),
    };
    let make_col =
        |id: ColumnId, api: &str, label: &str, ft: FieldType| -> Result<ColumnSpec, String> {
            Ok(ColumnSpec {
                column_id: Some(id),
                api_name: ApiName::new(api).map_err(|e| format!("api_name {api}: {e}"))?,
                display_name: DisplayName::new(label)
                    .map_err(|e| format!("display_name {label}: {e}"))?,
                field_type: ft,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            })
        };

    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(schema.table_id),
        api_name: ApiName::new("orders").map_err(|e| e.to_string())?,
        display_name: DisplayName::new("Aufträge").map_err(|e| e.to_string())?,
        description: String::new(),
        columns: vec![
            make_col(
                schema.col_order_no,
                "order_no",
                "Auftragsnr.",
                FieldType::Integer,
            )?,
            make_col(schema.col_customer, "customer", "Kunde", FieldType::Text)?,
            make_col(schema.col_city, "city", "Stadt", FieldType::Text)?,
            make_col(schema.col_status, "status", "Status", FieldType::Text)?,
            make_col(
                schema.col_amount,
                "amount_cents",
                "Betrag (Cent)",
                FieldType::Integer,
            )?,
        ],
    })))
    .map_err(|e| format!("CreateTable failed: {e}"))?;
    Ok(schema)
}

fn bulk_seed_orders(
    sqlite_path: &std::path::Path,
    schema: OrdersSchema,
    row_count: usize,
) -> Result<(), String> {
    let mut conn = Connection::open_with_flags(sqlite_path, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(|e| format!("open sqlite failed: {e}"))?;
    conn.pragma_update(None, "synchronous", "NORMAL")
        .map_err(|e| format!("pragma synchronous failed: {e}"))?;

    let sql = format!(
        "INSERT INTO \"t_{}\" (_id, _created_at, _updated_at, _deleted_at, \
         \"c_{}\", \"c_{}\", \"c_{}\", \"c_{}\", \"c_{}\") \
         VALUES (?1, ?2, ?2, NULL, ?3, ?4, ?5, ?6, ?7)",
        schema.table_id.to_hex32(),
        schema.col_order_no.to_hex32(),
        schema.col_customer.to_hex32(),
        schema.col_city.to_hex32(),
        schema.col_status.to_hex32(),
        schema.col_amount.to_hex32(),
    );
    let tx = conn
        .transaction()
        .map_err(|e| format!("begin tx failed: {e}"))?;
    {
        let mut stmt = tx
            .prepare(&sql)
            .map_err(|e| format!("prepare insert failed: {e}"))?;
        let base_ts: i64 = 1_735_550_000_000;
        for i in 0..row_count {
            let id_bytes = *Uuid::now_v7().as_bytes();
            let order_no = i64::try_from(100_001 + i).unwrap_or(i64::MAX);
            let customer = CUSTOMERS[i % CUSTOMERS.len()];
            let city = CITIES[(i * 7 + (i / 13)) % CITIES.len()];
            let status = STATUSES[(i * 3 + (i / 17)) % STATUSES.len()];
            let cents = 12_500_i64
                + i64::try_from((i.wrapping_mul(3_571).wrapping_add(197)) % 972_500).unwrap_or(0);
            stmt.execute(params![
                id_bytes.as_slice(),
                base_ts + i64::try_from(i).unwrap_or(0),
                order_no,
                customer,
                city,
                status,
                cents
            ])
            .map_err(|e| format!("insert row {i} failed: {e}"))?;
        }
    }
    tx.commit().map_err(|e| format!("commit failed: {e}"))
}

struct LoadedOrders {
    rows: Vec<OrderRow>,
    city_totals: Vec<(String, i64)>,
    total_revenue_cents: i64,
}

fn load_orders_and_city_totals(
    db: &Database,
    schema: OrdersSchema,
    row_count: usize,
) -> Result<LoadedOrders, String> {
    db.with_reader(|conn| {
        let mut loaded = Vec::with_capacity(row_count);
        let mut stmt = conn.prepare(&format!(
            "SELECT \"c_{}\", \"c_{}\", \"c_{}\", \"c_{}\", \"c_{}\" \
             FROM \"t_{}\" WHERE _deleted_at IS NULL ORDER BY \"c_{}\" ASC",
            schema.col_order_no.to_hex32(),
            schema.col_customer.to_hex32(),
            schema.col_city.to_hex32(),
            schema.col_status.to_hex32(),
            schema.col_amount.to_hex32(),
            schema.table_id.to_hex32(),
            schema.col_order_no.to_hex32(),
        ))?;
        let mut qrows = stmt.query([])?;
        while let Some(r) = qrows.next()? {
            let order_no = u64::try_from(r.get::<_, i64>(0)?).unwrap_or(0);
            let customer: String = r.get(1)?;
            let city: String = r.get(2)?;
            let status_raw: String = r.get(3)?;
            let status = STATUSES
                .iter()
                .copied()
                .find(|s| *s == status_raw)
                .unwrap_or("Offen");
            let amount_cents: i64 = r.get(4)?;
            let quarter = QUARTERS[(usize::try_from(order_no).unwrap_or(0)) % QUARTERS.len()];
            loaded.push(OrderRow {
                order_no,
                customer,
                city,
                status,
                quarter,
                amount_cents,
            });
        }

        let mut agg_stmt = conn.prepare(&format!(
            "SELECT \"c_{}\", SUM(\"c_{}\") FROM \"t_{}\" \
             WHERE _deleted_at IS NULL GROUP BY \"c_{}\" ORDER BY SUM(\"c_{}\") DESC",
            schema.col_city.to_hex32(),
            schema.col_amount.to_hex32(),
            schema.table_id.to_hex32(),
            schema.col_city.to_hex32(),
            schema.col_amount.to_hex32(),
        ))?;
        let mut totals = Vec::new();
        let mut grand_total: i64 = 0;
        let mut arows = agg_stmt.query([])?;
        while let Some(r) = arows.next()? {
            let city: String = r.get(0)?;
            let sum_cents: i64 = r.get(1)?;
            grand_total = grand_total.saturating_add(sum_cents);
            totals.push((city, sum_cents));
        }
        Ok(LoadedOrders {
            rows: loaded,
            city_totals: totals,
            total_revenue_cents: grand_total,
        })
    })
    .map_err(|e| format!("initial query failed: {e}"))
}

fn build_city_bar_chart(
    table_id: TableId,
    col_city: ColumnId,
    col_amount: ColumnId,
    city_totals: &[(String, i64)],
) -> Result<ChartScene, String> {
    let mut categories = Vec::with_capacity(city_totals.len());
    let mut points = Vec::with_capacity(city_totals.len());
    for (city, sum_cents) in city_totals {
        #[allow(clippy::cast_precision_loss)]
        let thousands = (*sum_cents as f64) / 100_000.0;
        categories.push(city.clone());
        points.push(ChartDataPoint {
            category_label: city.clone(),
            x: None,
            value: thousands,
            raw_value: format!("{thousands:.1}"),
            formatted_value: format!("{thousands:.0}k €"),
            category_filter_value: None,
        });
    }

    let data = ChartData {
        categories,
        series: vec![ChartSeriesData {
            label: "Umsatz (Tsd. €)".to_owned(),
            points,
        }],
    };
    let config = ChartConfig {
        kind: ChartKind::Bar,
        table_id,
        filter: None,
        category_column: Some(col_city),
        value_columns: vec![col_amount],
        aggregate: AggregateFunc::Sum(ColumnRef::User(col_amount)),
        series_column: None,
        x_column: None,
        y_column: None,
        title: Some("Umsatz nach Stadt (Tsd. €, SQLite GROUP BY)".to_owned()),
        show_legend: false,
        show_grid: true,
        max_categories: None,
    };
    build_chart_scene(&config, &data, 440.0, 230.0, Locale::De)
        .map_err(|e| format!("bar chart build failed: {e}"))
}

fn build_quarter_line_chart(
    table_id: TableId,
    col_amount: ColumnId,
    rows: &[OrderRow],
) -> Result<ChartScene, String> {
    let mut sums = [0_i64; 6];
    for row in rows {
        if let Some(pos) = QUARTERS.iter().position(|q| *q == row.quarter) {
            sums[pos] = sums[pos].saturating_add(row.amount_cents);
        }
    }
    let categories: Vec<String> = QUARTERS.iter().map(|q| (*q).to_owned()).collect();
    let points: Vec<ChartDataPoint> = QUARTERS
        .iter()
        .enumerate()
        .map(|(ix, q)| {
            #[allow(clippy::cast_precision_loss)]
            let millions = (sums[ix] as f64) / 100_000_000.0;
            // Add a gentle deterministic curve so the line chart highlights trend rendering.
            #[allow(clippy::cast_precision_loss)]
            let shaped = millions * (0.86 + 0.06 * (ix as f64));
            ChartDataPoint {
                category_label: (*q).to_owned(),
                x: None,
                value: shaped,
                raw_value: format!("{shaped:.2}"),
                formatted_value: format!("{shaped:.1} Mio €"),
                category_filter_value: None,
            }
        })
        .collect();

    let data = ChartData {
        categories,
        series: vec![ChartSeriesData {
            label: "Trend (Mio. €)".to_owned(),
            points,
        }],
    };
    let config = ChartConfig {
        kind: ChartKind::Area,
        table_id,
        filter: None,
        category_column: None,
        value_columns: vec![col_amount],
        aggregate: AggregateFunc::Sum(ColumnRef::User(col_amount)),
        series_column: None,
        x_column: None,
        y_column: None,
        title: Some("Quartals-Trend (Mio. €, skra-render Area)".to_owned()),
        show_legend: false,
        show_grid: true,
        max_categories: None,
    };
    build_chart_scene(&config, &data, 440.0, 230.0, Locale::De)
        .map_err(|e| format!("line chart build failed: {e}"))
}

/// Formats integer cents into German EUR notation (`1.234,56 €`).
#[must_use]
pub fn format_eur_de(cents: i64) -> String {
    let neg = cents < 0;
    let abs = cents.unsigned_abs();
    let euros = abs / 100;
    let frac = abs % 100;
    let int_str = format_thousands_de(euros);
    if neg {
        format!("-{int_str},{frac:02} €")
    } else {
        format!("{int_str},{frac:02} €")
    }
}

/// Formats an unsigned integer with German thousands dot separators (`100.000`).
#[must_use]
pub fn format_thousands_de(val: u64) -> String {
    let raw = val.to_string();
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len() + raw.len() / 3);
    for (ix, &b) in bytes.iter().enumerate() {
        let rem = bytes.len() - ix;
        if ix > 0 && rem.is_multiple_of(3) {
            out.push('.');
        }
        out.push(char::from(b));
    }
    out
}
