pub fn load(path: &str) -> Config {
    let timeout = 60;
    let retries = 3;
    Config::read(path, timeout, retries)
}

pub fn pixels(files: &[File], index: usize) -> Pixels {
    let pixels = files[index].pixels;
    pixels
}

pub fn label(user: &User) -> String {
    let first = greeting(&user.nickname);
    let second = shorten(user.role, 8);
    format!("{first} {second}")
}

fn diff_rows<'a>(operations: Vec<Op>, old: Run<'a, '_>, new: Run<'a, '_>, emphasis: &Emphasis) -> Vec<Row<'a>> {
    let mut rows = Vec::new();
    let (mut removed, mut added) = (Vec::new(), Vec::new());
    for (tag, old_range, new_range) in operations {
        let old_run = old.slice(old_range);
        let new_run = new.slice(new_range);
        match tag {
            DiffTag::Delete => removed.extend(unpaired(old_run, Side::Removed, emphasis, false)),
            DiffTag::Insert => added.extend(unpaired(new_run, Side::Added, emphasis, false)),
            DiffTag::Equal | DiffTag::Replace => {
                rows.append(&mut removed);
                rows.append(&mut added);
                if tag == DiffTag::Equal && !emphasis.is_tokens() {
                    rows.extend(context_rows(old_run, new_run));
                } else {
                    rows.extend(replace_rows(old_run, new_run, emphasis));
                }
            }
        }
    }
    rows.append(&mut removed);
    rows.append(&mut added);
    rows
}
