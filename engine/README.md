# RyM Engine

مكتبة واجهات بالـ wgpu: زجاج سائل وعليه مطر، أزرار وسلايدرات وحقول وقوائم، نص عربي، وأشياء ويندوز.

مثال صغير كامل: `examples/glass.rs`

```
cargo run --release -p rym-engine --example glass
```

من برنامج ثاني:

```toml
rym-engine = { git = "https://github.com/LuJhOn67/rym-engine" }
```

الفريم: `Glass::write` بعدين `Glass::behind` بعدين `Glass::onto` على صورة الشاشة، وبالأخير `Ui::end`.

---

A wgpu UI library: liquid glass with rain on it, widgets, Arabic text and the Windows pieces.
`examples/glass.rs` is a small complete app.

The glass optics (edge refraction, colour dispersion, the smooth merge between shapes) follow
[rust-glass](https://github.com/MasterKPG/rust-glass) by MasterKPG, Apache-2.0 or MIT.
