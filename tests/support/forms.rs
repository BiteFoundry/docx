use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use docx_cli::canvas::{dialog::FieldKind, CanvasApp};
pub fn submit_form(app: &mut CanvasApp, fields: &[(&str, &str)]) {
    let dialog = app
        .form_dialog
        .as_mut()
        .unwrap_or_else(|| panic!("expected form: {}", app.status));
    for &(name, value) in fields {
        let field = dialog.field_mut(name);
        if value == "<clear>" {
            assert!(field.clearable);
            field.clear = true;
            continue;
        }
        match &mut field.kind {
            FieldKind::Select { options, selected } => {
                *selected = options
                    .iter()
                    .position(|s| s == value)
                    .unwrap_or_else(|| panic!("{name}: {value} {options:?}"))
            }
            FieldKind::Checkbox(b) => *b = value.parse().unwrap(),
            _ => field.value = value.into(),
        }
    }
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL));
    assert!(
        app.form_dialog.is_none(),
        "{}: {:?}",
        app.status,
        app.form_dialog.as_ref().map(|d| d
            .fields
            .iter()
            .filter_map(|f| f.error.as_deref())
            .collect::<Vec<_>>())
    );
}
