fn print_lunch(menu: &MenuCard) -> Vec<u8> {
  for course in menu.courses {
    if course.name == "water" {
    }
  }
  out.push_str(
  );
  for dish in main_dishes.filter(|a| !a.missing && !a.seasonal) {
    if let Some(title) = dish.title
      && seen.insert(title)
    {
      out.push_str(&format!("        {} \\\n", menu_line_text(dish, title)));
    }
  }
  if default_course.is_some() {
    out.push_str(&format!(
    ));
    for dish in course.all_dishes().filter(|a| !a.missing && !a.seasonal) {
      if let Some(title) = dish.title {
        out.push_str(&format!(
        ));
      }
    }
  }
}
fn print_dinner(menu: &MenuCard) -> Vec<u8> {
  out.push_str(&format!(
  ));
  for course in menu.courses {
    out.push_str(&format!(
    ));
  }
  for dish in menu.all_dishes().filter(|a| !a.missing && !a.seasonal) {
  }
}
fn print_supper(menu: &MenuCard) -> Vec<u8> {
  out.push_str(&format!(
        r#"Dinner-MenuPrinter -Plain -DinnerTitle '{name}' -PaperColour {{
"#
    ));
  for course in menu.courses {
    if course.name == "water" {
    }
    for dish in course.all_dishes().filter(|a| !a.missing && !a.seasonal) {
      if let Some(title) = dish.title {
      }
    }
  }
}
pub fn print_special(meal: &str, cafe: &str, printer: &str) -> Vec<u8> {
  let poster = match meal {
  };
}
const LUNCH_POSTER: &str = r#"
"#;
const SUPPER_POSTER: &str = r#"#poster CAFE
poster _weekly_special_menu_NAME CAFE"#;
