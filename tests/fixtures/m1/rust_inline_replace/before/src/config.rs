pub fn load(path: &str) -> Config {
    let timeout = 30;
    let retries = 3;
    Config::read(path, timeout, retries)
}

pub fn pixels(files: &[File], index: usize) -> Pixels {
    let (_, pixels) = files[index];
    pixels
}

pub fn label(user: &User) -> String {
    let first = user.name.trim();
    let second = user.title.to_uppercase();
    format!("{first} {second}")
}

fn diff_rows<'a>(operations: Vec<Op>, old: Run<'a, '_>, new: Run<'a, '_>, emphasis: &Emphasis) -> Vec<Row<'a>> {
    let mut rows = Vec::new();
    for (tag, old_range, new_range) in operations {
        let old_run = old.slice(old_range);
        let new_run = new.slice(new_range);
        match tag {
            DiffTag::Equal if !emphasis.is_tokens() => rows.extend(context_rows(old_run, new_run)),
            DiffTag::Delete => rows.extend(unpaired(old_run, Side::Removed, emphasis, false)),
            DiffTag::Insert => rows.extend(unpaired(new_run, Side::Added, emphasis, false)),
            DiffTag::Replace | DiffTag::Equal => {
                rows.extend(replace_rows(old_run, new_run, emphasis));
            }
        }
    }
    group_changes(rows)
}
