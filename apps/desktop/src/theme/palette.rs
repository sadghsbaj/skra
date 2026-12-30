//! Generated OKLCH design tokens mapped into GPUI `Hsla` colors and layout constants.

#[rustfmt::skip]
#[path = "../../../../schemas/generated/tokens.rs"]
pub mod generated;

use gpui_kit::{Hsla, rgb};
use skra_render::ChartColorRole;

/// Resolved Light/Dark × Standard/High-Contrast semantic color palette derived 1:1 from
/// `schemas/tokens/design-tokens.json`.
#[derive(Clone, Copy, Debug)]
pub struct SkraPalette {
    /// Whether this palette targets dark surfaces.
    pub is_dark: bool,
    /// Whether this palette targets WCAG AAA high-contrast tokens.
    pub is_high_contrast: bool,
    pub surface: Hsla,
    pub surface_dim: Hsla,
    pub surface_bright: Hsla,
    pub surface_container_lowest: Hsla,
    pub surface_container_low: Hsla,
    pub surface_container: Hsla,
    pub surface_container_high: Hsla,
    pub surface_container_highest: Hsla,
    pub on_surface: Hsla,
    pub on_surface_variant: Hsla,
    pub primary: Hsla,
    pub on_primary: Hsla,
    pub primary_container: Hsla,
    pub on_primary_container: Hsla,
    pub secondary: Hsla,
    pub on_secondary: Hsla,
    pub secondary_container: Hsla,
    pub on_secondary_container: Hsla,
    pub tertiary: Hsla,
    pub on_tertiary: Hsla,
    pub tertiary_container: Hsla,
    pub on_tertiary_container: Hsla,
    pub success: Hsla,
    pub on_success: Hsla,
    pub success_container: Hsla,
    pub on_success_container: Hsla,
    pub warning: Hsla,
    pub on_warning: Hsla,
    pub warning_container: Hsla,
    pub on_warning_container: Hsla,
    pub error: Hsla,
    pub on_error: Hsla,
    pub error_container: Hsla,
    pub on_error_container: Hsla,
    pub outline: Hsla,
    pub outline_variant: Hsla,
    pub chart_series: [Hsla; 8],
}

impl SkraPalette {
    /// Builds the standard-contrast Light or Dark palette.
    #[must_use]
    pub fn for_dark(is_dark: bool) -> Self {
        Self::for_theme(is_dark, false)
    }

    /// Builds the exact Light/Dark × Standard/High-Contrast palette.
    #[must_use]
    pub fn for_theme(is_dark: bool, high_contrast: bool) -> Self {
        macro_rules! build_palette {
            ($dark:expr, $hc:expr, $mod:path, $charts:path) => {{
                use $mod as c;
                Self {
                    is_dark: $dark,
                    is_high_contrast: $hc,
                    surface: rgb(c::SURFACE).into(),
                    surface_dim: rgb(c::SURFACE_DIM).into(),
                    surface_bright: rgb(c::SURFACE_BRIGHT).into(),
                    surface_container_lowest: rgb(c::SURFACE_CONTAINER_LOWEST).into(),
                    surface_container_low: rgb(c::SURFACE_CONTAINER_LOW).into(),
                    surface_container: rgb(c::SURFACE_CONTAINER).into(),
                    surface_container_high: rgb(c::SURFACE_CONTAINER_HIGH).into(),
                    surface_container_highest: rgb(c::SURFACE_CONTAINER_HIGHEST).into(),
                    on_surface: rgb(c::ON_SURFACE).into(),
                    on_surface_variant: rgb(c::ON_SURFACE_VARIANT).into(),
                    primary: rgb(c::PRIMARY).into(),
                    on_primary: rgb(c::ON_PRIMARY).into(),
                    primary_container: rgb(c::PRIMARY_CONTAINER).into(),
                    on_primary_container: rgb(c::ON_PRIMARY_CONTAINER).into(),
                    secondary: rgb(c::SECONDARY).into(),
                    on_secondary: rgb(c::ON_SECONDARY).into(),
                    secondary_container: rgb(c::SECONDARY_CONTAINER).into(),
                    on_secondary_container: rgb(c::ON_SECONDARY_CONTAINER).into(),
                    tertiary: rgb(c::TERTIARY).into(),
                    on_tertiary: rgb(c::ON_TERTIARY).into(),
                    tertiary_container: rgb(c::TERTIARY_CONTAINER).into(),
                    on_tertiary_container: rgb(c::ON_TERTIARY_CONTAINER).into(),
                    success: rgb(c::SUCCESS).into(),
                    on_success: rgb(c::ON_SUCCESS).into(),
                    success_container: rgb(c::SUCCESS_CONTAINER).into(),
                    on_success_container: rgb(c::ON_SUCCESS_CONTAINER).into(),
                    warning: rgb(c::WARNING).into(),
                    on_warning: rgb(c::ON_WARNING).into(),
                    warning_container: rgb(c::WARNING_CONTAINER).into(),
                    on_warning_container: rgb(c::ON_WARNING_CONTAINER).into(),
                    error: rgb(c::ERROR).into(),
                    on_error: rgb(c::ON_ERROR).into(),
                    error_container: rgb(c::ERROR_CONTAINER).into(),
                    on_error_container: rgb(c::ON_ERROR_CONTAINER).into(),
                    outline: rgb(c::OUTLINE).into(),
                    outline_variant: rgb(c::OUTLINE_VARIANT).into(),
                    chart_series: $charts.map(|hex| rgb(hex).into()),
                }
            }};
        }

        match (is_dark, high_contrast) {
            (true, false) => build_palette!(
                true,
                false,
                generated::colors::dark,
                generated::colors::CHART_SERIES_DARK
            ),
            (true, true) => build_palette!(
                true,
                true,
                generated::colors::dark_high_contrast,
                generated::colors::CHART_SERIES_DARK
            ),
            (false, false) => build_palette!(
                false,
                false,
                generated::colors::light,
                generated::colors::CHART_SERIES_LIGHT
            ),
            (false, true) => build_palette!(
                false,
                true,
                generated::colors::light_high_contrast,
                generated::colors::CHART_SERIES_LIGHT
            ),
        }
    }

    /// Resolves a semantic [`ChartColorRole`] from `skra-render` into a GPUI [`Hsla`] color.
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
