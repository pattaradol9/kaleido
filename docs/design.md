# Design standard

Kaleido is one interface made of a few kinds of surface: pages, side panels, drawers and dialogs.
Each kind has one padding, one set of heights and one type scale, and they live in
[`src/ui/mod.rs`](../src/ui/mod.rs) so that a screen cannot invent its own. This document says which
token to reach for; `src/ui/design_rules.rs` enforces the parts that a test can see.

## Controls

Build every control from the shared ones in `src/ui/mod.rs`. Do not hand-size or restyle one in a
page.

| What | Use |
| --- | --- |
| Text button | `Button` — `Variant::Secondary` (default), `.primary()`, `.danger()`; `.square()` for icon-only |
| Icon-only button | `Button::new("", p).icon(..).square()`, or `icon_button` where there is no label |
| Text field | `text_field`, or `text_edit` to set an id or font |
| Number field | `number_field`, or `number_field_with` for a suffix or decimals |
| Dropdown | `select` / `select_menu` / `select_field` — never `egui::ComboBox` |
| Checkbox | `checkbox`, or `checkbox_centered` in a table cell |
| Search | `search_box`, `search_field` |
| Table | `data_table`, or `data_table_with_selection` when rows can be checked |
| Segmented choice | `segmented` |
| App icon style | `app_icon_choice` |
| Tabs | `tab` |
| Card | `card` / `card_frame`, `card_rows` for hairline rows inside one |
| Chip, tag, pill | `chip`, `tag`, `pill` |
| Page-level key/value rows | `rows`, `kv_row`, `kv` |

Every text button is `size::CONTROL` tall and every icon-only button is a `size::CONTROL` square.
There is deliberately no smaller button variant; a denser row is a smaller *gap*, not a smaller
control.

## Spacing

All margins, paddings and gaps come from `space`: `XXS` 2, `XS` 4, `S` 8, `M` 12, `L` 16, `XL` 24,
`XXL` 32. A literal number in one of those places is a screen that will not line up with its
neighbours.

`pad` names the padding of a surface, so the same kind of surface always starts its content the same
distance in:

| Surface | Padding | Frame |
| --- | --- | --- |
| Page body (cluster pages, Preferences, catalog) | `pad::PAGE_X` × `pad::PAGE_Y` (24 × 16) | `page_frame` |
| Side panel (cluster sidebar, Preferences nav) | `space::M` sides, `pad::PANEL` top, `space::S` bottom | `side_panel_frame` |
| Drawer body | `pad::PANEL` (16) | — |
| Dialog body | `space::XL` (24) | `dialog_frame` |
| Card | `space::L` (16) | `card_frame` |
| Menu | `space::S` (8) | egui's menu frame |

Scroll bars sit `pad::SCROLL` (2) inside the border of the box they are in, everywhere. Use
`scroll_to_edge` / `scroll_within` rather than a bare `ScrollArea` so the gap is right.

Gaps inside a surface follow the caller: `space::S` between related rows, `space::M` between blocks
within a card, `space::XL` between groups and sections. `card_gap` and `card_columns` keep a grid of
cards `CARD_GAP` apart in both directions.

## Type

Text takes a size from `text`. Do not write `.size(13.0)`; write `.size(text::M)`.

| Token | Size | For |
| --- | --- | --- |
| `text::XS` | 11 | Captions, table headers, badges, metadata |
| `text::S` | 12 | Hints and muted secondary copy |
| `text::M` | 13 | Body: labels, controls, table cells, menu rows |
| `text::NAV` | 13.5 | Top-level cluster and Preferences navigation. Nested entries use `text::M`. Only the selected entry uses medium weight. |
| `text::L` | 15 | Card titles and drawer names |
| `text::XL` | 17 | A dialog's title |
| `text::XXL` | 20 | A page's title; an empty state's |
| `text::DISPLAY` | 24 | A figure the eye should land on: stat values, percentages |

Small uppercase captions go through `caption`, which is the only style the app uses for one, at
`text::XS` with `text::CAPTION_SPACING`. `section` adds the hairline under it.

Monospace is for machine text only — paths, commands, YAML, identifiers — and takes the `text::S`
size unless it is a code block.

The chat is a reading surface and runs a step larger, with its own scale and line height
(`TEXT_BASE` … `LINE_HEIGHT_RATIO` in `src/ui/chat.rs`). That is the one place a size outside
`text` is expected.

## Heights and widths

| Token | Value | For |
| --- | --- | --- |
| `size::CONTROL` | 28 | Buttons, fields, pickers |
| `size::CONTROL_S` | 22 | Small buttons inside rows and cards |
| `size::NAV_ROW` | 28 | A sidebar or nav row |
| `size::MENU_ROW` | 30 | A menu row, a select's list row |
| `size::APP_ICON` | 52 | An app icon in the picker |
| `size::HOTBAR_ICON` | 36 | The logo and each cluster's avatar in the hotbar |
| `size::TABLE_HEADER` | 28 | A table's header row |
| `size::TABLE_ROW` | 30 | A table's body row |
| `size::TOP_BAR` | 48 | The cluster top bar |
| `size::TITLE_BAR` | 36 | The window titlebar |
| `size::DOCK_TAB_ROW` | 32 | The dock's tab row |
| `size::STATUS_BAR` | 24 | The cluster status bar |
| `width::SIDE_PANEL` | 248 | The cluster sidebar and the Preferences nav |
| `width::SIDE_PANEL_MIN` | 208 | How narrow a side panel may be dragged |
| `width::HOTBAR` | 64 | The hotbar down the far left |
| `width::DIALOG` | 460 | A dialog holding a message or a short form |
| `width::DIALOG_WIDE` | 680 | A dialog showing a form beside a preview |
| `width::DIALOG_XL` | 1360 | The widest a dialog with navigation, form and preview grows (smart form) |
| `width::DIALOG_NAV` | 176 | The navigation column down the left of such a dialog |
| `width::SEARCH` | 240 | A search field in a top bar |
| `width::SEARCH_NARROW_MIN` | 100 | Minimum width of the search field and namespace picker when a narrow top bar splits them |
| `width::LOG_SEARCH` | 340 | Maximum width of the log search field |
| `width::NAMESPACE_PICKER` | 280 | Namespace picker, its menu and the search field beside it in the cluster top bar |
| `width::NAMESPACE_PICKER_NARROW` | 220 | The same three in the narrow cluster top bar, at most |
| `width::LOG_SOURCE_PICKER` | 240 | Maximum width of the pod or container picker in a log tab |

The cluster sidebar is resizable within `width::SIDE_PANEL_MIN` and `width::SIDE_PANEL_SHARE` of the
window. Preferences mirrors the cluster sidebar width and cannot be resized independently.
Both panels use the primary text colour for top-level navigation labels, including unselected rows.

## Radius

`radius::S` 6 for tags and chips, `radius::M` 8 for buttons, fields, rows and menu items,
`radius::L` 12 (also `CARD_RADIUS`) for cards and the command palette, `radius::XL` 14 for dialogs.
Every widget state gets `radius::M` in `theme::apply`, so egui's own widgets match.

## Rules the tests guard

`cargo test --lib` runs `src/ui/design_rules.rs`, which fails the build when:

- a dropdown is built with `egui::ComboBox` instead of `select`
- a number input is built with `egui::DragValue` instead of `number_field`
- a text input is built with `egui::TextEdit::singleline` outside the shared helpers
- a small button variant is used
- a Preferences field is given a literal width instead of `FIELD_WIDTH`
- text is given a size outside `text`
- a page body pads itself instead of using `page_frame`

## Adding a screen

1. Draw it inside a `CentralPanel` with `page_frame`, and put its scrollable content in
   `scroll_to_edge(ui, pad::PAGE_X, ..)`.
2. Take every colour from the `Palette`, never a literal.
3. Take every size, gap and text size from the modules above.
4. Use the shared controls for anything the user can act on.
5. Run `cargo test --lib` — the guards check the rules this document states.

## Page states

Use `page_loading` while waiting for the first response. Keep existing data visible during
a refresh and show its status in the toolbar. For a failed request with no visible data,
use `page_error` with a short explanation and expandable, copyable details. Offer manual
retry when the page has no refresh control and does not retry automatically. Use `empty`
or `empty_with_icon` for a successful empty result, distinguishing a search with no matches.
