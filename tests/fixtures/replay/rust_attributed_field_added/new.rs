pub struct Settings {
    pub mode: Mode,
    #[cfg(feature = "wide")]
    /// Whether to use wide colour.
    #[serde(default)]
    pub wide: bool,
}
