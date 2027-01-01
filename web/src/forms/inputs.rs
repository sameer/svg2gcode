use std::num::ParseFloatError;

use paste::paste;
use svg2star::lower::validate_selector_filter;
use web_sys::HtmlInputElement;
use yew::prelude::*;
use yewdux::functional::{use_store, use_store_value};

use crate::{
    state::{AppState, FormState},
    ui::{FormGroup, Input},
};

macro_rules! form_input {
    ($($name: ident {
        $label: literal,
        $desc: literal,
        $form_accessor: expr $(=> $form_idx: literal)?,
        $app_accessor: expr $(=> $app_idx: literal)?,
    })*) => {
        $(
            paste! {
                #[function_component([<$name Input>])]
                pub fn [<$name:snake:lower _input>]() -> Html {
                    let app_state = use_store_value::<AppState>();
                    let (form_state, form_dispatch) = use_store::<FormState>();
                    let oninput = form_dispatch.reduce_mut_callback_with(|state, event: InputEvent| {
                        let value = event.target_unchecked_into::<web_sys::HtmlInputElement>().value();
                        let parsed = value.parse::<f64>();

                        // Handle Option origins
                        $(
                            let _ = $app_idx;
                            let parsed = if value.is_empty() { None } else { Some(parsed) };
                        )?
                        state.$form_accessor $([$form_idx])? = parsed;
                    });
                    html! {
                        // unwrap_or(&Ok(0.)) is just a macro hack to make None a valid state
                        <FormGroup success={form_state.$form_accessor $([$form_idx] .as_ref().unwrap_or(&Ok(0.)))?.is_ok()}>
                            <Input<f64, ParseFloatError> label=$label desc=$desc
                                default={app_state.$app_accessor $([$app_idx])?}
                                parsed={form_state.$form_accessor $([$form_idx])?.clone()}
                                oninput={oninput}
                            />
                        </FormGroup>
                    }
                }
            }
        )*
    };
}

form_input! {
    Tolerance {
        "Tolerance",
        "Curve interpolation tolerance (mm)",
        tolerance,
        settings.conversion.tolerance,
    }
    Feedrate {
        "Feedrate",
        "Machine feedrate (mm/min)",
        feedrate,
        settings.conversion.feedrate,
    }
    Dpi {
        "Dots per Inch",
        "Used for scaling pixel and unitless SVG units",
        dpi,
        settings.conversion.inner.dpi,
    }
    OriginX {
        "Origin X (mm)",
        "X-axis position of the bottom-left corner of the page. Leave empty to disable.",
        origin => 0,
        settings.conversion.inner.origin => 0,
    }
    OriginY {
        "Origin Y (mm)",
        "Y-axis position of the bottom-left corner of the page. Leave empty to disable.",
        origin => 1,
        settings.conversion.inner.origin => 1,
    }
    DedupeTolerance {
        "Duplicate tolerance (mm)",
        "Parallel strokes closer than this count as the same ink. 0 disables the geometric duplicate pass.",
        dedupe_tolerance_mm,
        settings.conversion.inner.dedupe_tolerance_mm,
    }
    PenDownBridge {
        "Pen-down bridge gap (mm)",
        "Bridge gaps up to this size with the pen down when the connector runs along existing ink. 0 always lifts.",
        pen_down_bridge_mm,
        settings.conversion.inner.pen_down_bridge_mm,
    }
}

/// CSS selector choosing which SVG elements are converted. Empty disables filtering.
#[function_component(SelectorFilterInput)]
pub fn selector_filter_input() -> Html {
    let app_state = use_store_value::<AppState>();
    let (form_state, form_dispatch) = use_store::<FormState>();
    let oninput = form_dispatch.reduce_mut_callback_with(|state, event: InputEvent| {
        let value = event.target_unchecked_into::<HtmlInputElement>().value();
        state.selector_filter = if value.trim().is_empty() {
            None
        } else {
            Some(validate_selector_filter(&value).map(|()| value))
        };
    });
    html! {
        <FormGroup success={form_state.selector_filter.as_ref().map(Result::is_ok)}>
            <Input<String, String>
                label="Selector filter"
                desc="Only convert SVG elements matching this CSS selector (supports :not, :is and :has). Leave empty to convert everything."
                placeholder={Some(":not(#background)".to_owned())}
                default={app_state.settings.conversion.inner.selector_filter.clone()}
                parsed={form_state.selector_filter.clone()}
                oninput={oninput}
            />
        </FormGroup>
    }
}
