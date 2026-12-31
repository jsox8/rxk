use std::fmt::Write;

const MAIN: &str = include_str!("../plugin/src/Main.server.luau");
const MODULES: &[(&str, &str)] = &[
    ("Host", include_str!("../plugin/src/Host.luau")),
    ("Session", include_str!("../plugin/src/Session.luau")),
    ("Tree", include_str!("../plugin/src/Tree.luau")),
    ("View", include_str!("../plugin/src/View.luau")),
];

fn item(xml: &mut String, class: &str, name: &str, source: Option<&str>, children: &str) {
    let _ = write!(
        xml,
        "<Item class=\"{class}\" referent=\"{name}\"><Properties><string name=\"Name\">{name}</string>"
    );
    if let Some(source) = source {
        let source = source
            .replace("\r\n", "\n")
            .replace("]]>", "]]]]><![CDATA[>");
        let _ = write!(
            xml,
            "<ProtectedString name=\"Source\"><![CDATA[{source}]]></ProtectedString>"
        );
    }
    let _ = write!(xml, "</Properties>{children}</Item>");
}

pub fn build() -> String {
    let mut scripts = String::new();
    item(&mut scripts, "Script", "Main", Some(MAIN), "");
    for (name, source) in MODULES {
        item(&mut scripts, "ModuleScript", name, Some(source), "");
    }
    let mut xml = String::from("<roblox version=\"4\">");
    item(&mut xml, "Folder", "rxk", None, &scripts);
    xml.push_str("</roblox>\n");
    xml
}
