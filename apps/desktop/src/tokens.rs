//! Generated OKLCH design tokens mapped into GPUI `Hsla` colors and layout constants.

#[rustfmt::skip]
#[path = "../../../schemas/generated/tokens.rs"]
pub mod generated;

use gpui_kit::{Hsla, rgb};
use skra_render::ChartColorRole;

/// Resolved Light or Dark semantic color palette derived 1:1 from `schemas/tokens/design-tokens.json`.
#[derive(Clone, Copy, Debug)]
pub struct SkraPalette {
    pub is_dark: bool,
    pub surface: Hsla,
    pub surface_container_lowest: Hsla,
    pub surface_container_low: Hsla,
    pub surface_container: Hsla,
    pub surface_container_high: Hsla,
    pub on_surface: Hsla,
    pub on_surface_variant: Hsla,
    pub primary: Hsla,
    pub on_primary: Hsla,
    pub primary_container: Hsla,
    pub on_primary_container: Hsla,
    pub secondary: Hsla,
    pub secondary_container: Hsla,
    pub on_secondary_container: Hsla,
    pub tertiary: Hsla,
    pub success: Hsla,
    pub success_container: Hsla,
    pub on_success_container: Hsla,
    pub warning: Hsla,
    pub warning_container: Hsla,
    pub on_warning_container: Hsla,
    pub error: Hsla,
    pub error_container: Hsla,
    pub on_error_container: Hsla,
    pub outline: Hsla,
    pub outline_variant: Hsla,
    pub chart_series: [Hsla; 8],
}

impl SkraPalette {
    #[must_use]
    pub fn for_dark(is_dark: bool) -> Self {
        if is_dark {
            use generated::colors::dark as c;
            Self {
                is_dark: true,
                surface: rgb(c::SURFACE).into(),
                surface_container_lowest: rgb(c::SURFACE_CONTAINER_LOWEST).into(),
                surface_container_low: rgb(c::SURFACE_CONTAINER_LOW).into(),
                surface_container: rgb(c::SURFACE_CONTAINER).into(),
                surface_container_high: rgb(c::SURFACE_CONTAINER_HIGH).into(),
                on_surface: rgb(c::ON_SURFACE).into(),
                on_surface_variant: rgb(c::ON_SURFACE_VARIANT).into(),
                primary: rgb(c::PRIMARY).into(),
                on_primary: rgb(c::ON_PRIMARY).into(),
                primary_container: rgb(c::PRIMARY_CONTAINER).into(),
                on_primary_container: rgb(c::ON_PRIMARY_CONTAINER).into(),
                secondary: rgb(c::SECONDARY).into(),
                secondary_container: rgb(c::SECONDARY_CONTAINER).into(),
                on_secondary_container: rgb(c::ON_SECONDARY_CONTAINER).into(),
                tertiary: rgb(c::TERTIARY).into(),
                success: rgb(c::SUCCESS).into(),
                success_container: rgb(c::SUCCESS_CONTAINER).into(),
                on_success_container: rgb(c::ON_SUCCESS_CONTAINER).into(),
                warning: rgb(c::WARNING).into(),
                warning_container: rgb(c::WARNING_CONTAINER).into(),
                on_warning_container: rgb(c::ON_WARNING_CONTAINER).into(),
                error: rgb(c::ERROR).into(),
                error_container: rgb(c::ERROR_CONTAINER).into(),
                on_error_container: rgb(c::ON_ERROR_CONTAINER).into(),
                outline: rgb(c::OUTLINE).into(),
                outline_variant: rgb(c::OUTLINE_VARIANT).into(),
                chart_series: generated::colors::CHART_SERIES_DARK.map(|hex| rgb(hex).into()),
            }
        } else {
            use generated::colors::light as c;
            Self {
                is_dark: false,
                surface: rgb(c::SURFACE).into(),
                surface_container_lowest: rgb(c::SURFACE_CONTAINER_LOWEST).into(),
                surface_container_low: rgb(c::SURFACE_CONTAINER_LOW).into(),
                surface_container: rgb(c::SURFACE_CONTAINER).into(),
                surface_container_high: rgb(c::SURFACE_CONTAINER_HIGH).into(),
                on_surface: rgb(c::ON_SURFACE).into(),
                on_surface_variant: rgb(c::ON_SURFACE_VARIANT).into(),
                primary: rgb(c::PRIMARY).into(),
                on_primary: rgb(c::ON_PRIMARY).into(),
                primary_container: rgb(c::PRIMARY_CONTAINER).into(),
                on_primary_container: rgb(c::ON_PRIMARY_CONTAINER).into(),
                secondary: rgb(c::SECONDARY).into(),
                secondary_container: rgb(c::SECONDARY_CONTAINER).into(),
                on_secondary_container: rgb(c::ON_SECONDARY_CONTAINER).into(),
                tertiary: rgb(c::TERTIARY).into(),
                success: rgb(c::SUCCESS).into(),
                success_container: rgb(c::SUCCESS_CONTAINER).into(),
                on_success_container: rgb(c::ON_SUCCESS_CONTAINER).into(),
                warning: rgb(c::WARNING).into(),
                warning_container: rgb(c::WARNING_CONTAINER).into(),
                on_warning_container: rgb(c::ON_WARNING_CONTAINER).into(),
                error: rgb(c::ERROR).into(),
                error_container: rgb(c::ERROR_CONTAINER).into(),
                on_error_container: rgb(c::ON_ERROR_CONTAINER).into(),
                outline: rgb(c::OUTLINE).into(),
                outline_variant: rgb(c::OUTLINE_VARIANT).into(),
                chart_series: generated::colors::CHART_SERIES_LIGHT.map(|hex| rgb(hex).into()),
            }
        }
    }

    #[must_use]
    pub fn resolve_chart_color(self, role: ChartColorRole) -> Hsla {
        match role {
            ChartColorRole::Primary => self.primary,
            ChartColorRole::Secondary => self.secondary,
            ChartColorRole::Tertiary => self.tertiary,
            ChartColorRole::OnSurface => self.on_surface,
            ChartColorRole::OnSurfaceVariant => self.on_surface_variant,
            ChartColorRole::OutlineVariant => self.outline_variant,
            ChartColorRole::Surface => self.surface,
            ChartColorRole::SurfaceContainerLow => self.surface_container_low,
            ChartColorRole::ChartSeries(ix) => self.chart_series[ix % self.chart_series.len()],
        }
    }
}
