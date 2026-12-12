fn chart(app: &mut docx_cli::canvas::CanvasApp, title: &str, labels: &[&str]) {
    let data = app.form_dialog.as_mut().unwrap().field_mut("Data");
    let docx_cli::canvas::dialog::FieldKind::Grid { rows, .. } = &mut data.kind else {
        panic!()
    };
    assert_eq!(labels.len(), rows.len());
    for (r, label) in rows.iter_mut().zip(labels) {
        r[0] = label.to_string();
    }
    forms::submit_form(app, &[("Title", title)]);
}
