//! Longer help for settings that need more than a one-line description.

use yew::prelude::*;

use crate::ui::Help;

/// Help for [`super::inputs::SelectorFilterInput`].
#[function_component(SelectorFilterHelp)]
pub fn selector_filter_help() -> Html {
    let examples = [
        (
            ":not(#background)",
            "Skip the element with id \"background\".",
        ),
        (
            "#layer1 *",
            "Only convert what is inside the element with id \"layer1\".",
        ),
        (
            ":not(g#hidden *)",
            "Skip everything inside the group with id \"hidden\".",
        ),
        (
            ":not([stroke=\"#ffffff\"])",
            "Skip shapes with a white stroke.",
        ),
        (
            ":not(.guide, .cut)",
            "Skip elements with class \"guide\" or \"cut\".",
        ),
        (
            ":not([d^=\" M 0.00 0.00 L 683.00 0.00\"])",
            "Skip the path whose data starts with this text, i.e. a page-sized border.",
        ),
    ];

    html! {
        <Help title="How to use the selector filter">
            <p>
                {"Only SVG elements matching this CSS selector are converted. Use "}
                <code>{":not(...)"}</code>
                {" to convert everything except what you list."}
            </p>
            <table>
                { for examples.iter().map(|(selector, meaning)| html! {
                    <tr><td><code>{ *selector }</code></td><td>{ *meaning }</td></tr>
                }) }
            </table>
            <p><strong>{"Finding what to target"}</strong></p>
            <ul>
                <li>{"In Inkscape, open Edit › XML Editor (Ctrl+Shift+X) and click a shape to see its id, class and attributes."}</li>
                <li>{"In a browser, open the SVG file, right-click a shape and choose Inspect."}</li>
                <li>{"Shapes from image tracing usually have no id. Match them by an attribute instead, such as "}<code>{"[fill=...]"}</code>{" or the start of their path data with "}<code>{"[d^=...]"}</code>{"."}</li>
                <li>{"Ids containing special characters need a backslash before them. For example, the id \"#fafafcff\" is written "}<code>{"#\\#fafafcff"}</code>{"."}</li>
            </ul>
            <p><strong>{"Supported"}</strong></p>
            <ul>
                <li>{"Tag names, "}<code>{"#id"}</code>{", "}<code>{".class"}</code>{", "}<code>{"*"}</code></li>
                <li>{"Attributes: "}<code>{"[a]"}</code>{" "}<code>{"[a=v]"}</code>{" "}<code>{"[a^=v]"}</code>{" starts with, "}<code>{"[a$=v]"}</code>{" ends with, "}<code>{"[a*=v]"}</code>{" contains"}</li>
                <li>{"Inside "}<code>{"a b"}</code>{", directly inside "}<code>{"a > b"}</code>{", and lists "}<code>{"a, b"}</code></li>
                <li><code>{":not()"}</code>{", "}<code>{":is()"}</code>{" and "}<code>{":has()"}</code></li>
            </ul>
            <p>{"Not supported: "}<code>{":first-child"}</code>{", "}<code>{":nth-child()"}</code>{", "}<code>{"+"}</code>{" and "}<code>{"~"}</code>{"."}</p>
            <p>{"Leave the field empty to convert everything. An invalid selector is marked in red and Save stays disabled until it is fixed."}</p>
        </Help>
    }
}
