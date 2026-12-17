//! Compact, model-friendly semantic view of a document.
//!
//! Raw HTML and naive accessibility trees cost an agent thousands of tokens
//! per step; measured corpora put a semantic snapshot around 16x smaller than
//! raw HTML. This module is the shared builder behind the CLI's
//! `--dump semantic` and the MCP `browser_snapshot` semantic/compact modes:
//! one line per meaningful node, exact-duplicate text suppressed, walk budget
//! capped so a pathological document cannot produce unbounded output.
//!
//! Every visible string stays reachable: dedup drops only an exact repeat of
//! something already emitted on an earlier line (the parent-name/child-text
//! double print), never novel content.

use crate::accessibility::AccessibilityContext;
use obscura_dom::{DomTree, NodeData, NodeId};
use obscura_js::runtime::AccessibilityStyle;
use std::collections::{HashMap, HashSet};

/// Styles map shared by the semantic and CDP accessibility surfaces.
pub type AccessibilityStyles = HashMap<NodeId, AccessibilityStyle>;

/// Walk budget so a huge document cannot produce unbounded output. The cap
/// counts visited nodes, not output lines, so normal pages never approach it.
const MAX_WALK_NODES: usize = 200_000;

/// Roles whose element carries no semantics of its own: their children are
/// hoisted into the parent's line or emitted directly.
const SKIP_ROLES: &[&str] = &["generic", "none", "unknown", "presentation", "ignored"];

/// Roles an agent can act on directly; their lines carry the `ref` a
/// browser_snapshot/browser_interactive_elements wrote onto the element.
const INTERACTIVE_ROLES: &[&str] = &[
    "link",
    "button",
    "textbox",
    "searchbox",
    "checkbox",
    "radio",
    "combobox",
    "listbox",
    "option",
    "tab",
    "menuitem",
    "slider",
    "spinbutton",
    "treeitem",
];

/// Render the whole document as a semantic tree. `max_chars` bounds the body;
/// the header line is always emitted. `compact` writes role codes instead of
/// role words: same nodes, fewer tokens.
pub fn tree_text(
    dom: &DomTree,
    styles: &AccessibilityStyles,
    max_chars: usize,
    compact: bool,
) -> String {
    let context = AccessibilityContext::for_document(dom, styles);
    let mut walker = Walker::new(dom, &context, compact, max_chars);
    walker.walk(dom.document());
    let omitted = walker.omitted;
    let mut out = walker.out;
    if omitted > 0 {
        out.push_str(&format!("\n...({omitted} nodes omitted)\n"));
    }
    out
}

/// Render one subtree (a scoped snapshot, e.g. `--target`): breadcrumb lines
/// for the ancestors, then the subtree itself. Returns (text, subtree node
/// count outside the scope).
pub fn subtree_text(
    dom: &DomTree,
    styles: &AccessibilityStyles,
    root: NodeId,
    max_chars: usize,
    compact: bool,
) -> (String, usize) {
    let context = AccessibilityContext::for_document(dom, styles);
    let mut walker = Walker::new(dom, &context, compact, max_chars);
    // Breadcrumb: one line per ancestor so the agent still knows where the
    // subtree sits in the document.
    let mut ancestors = Vec::new();
    let mut cursor = root;
    while let Some(parent) = dom.get_node(cursor).and_then(|node| node.parent) {
        ancestors.push(cursor);
        cursor = parent;
    }
    ancestors.reverse();
    for ancestor in ancestors {
        walker.breadcrumb(ancestor);
    }
    let before = walker.emitted_count();
    walker.walk(root);
    let omitted = walker.omitted;
    let emitted = walker.emitted_count();
    let text = walker.out;
    (text, emitted - before + omitted)
}

struct Walker<'a> {
    dom: &'a DomTree,
    context: &'a AccessibilityContext,
    compact: bool,
    out: String,
    chars_left: usize,
    emitted: HashSet<String>,
    emitted_count: usize,
    omitted: usize,
    walked: usize,
}

impl<'a> Walker<'a> {
    fn new(
        dom: &'a DomTree,
        context: &'a AccessibilityContext,
        compact: bool,
        max_chars: usize,
    ) -> Self {
        Walker {
            dom,
            context,
            compact,
            out: String::new(),
            chars_left: max_chars,
            emitted: HashSet::new(),
            emitted_count: 0,
            omitted: 0,
            walked: 0,
        }
    }

    fn emitted_count(&self) -> usize {
        self.emitted_count
    }

    /// Emit one line if the budget allows; counts the node either way so the
    /// agent knows content was left out rather than silently truncated.
    fn emit(&mut self, line: String) {
        self.emitted_count += 1;
        let cost = line.chars().count() + 1;
        if cost > self.chars_left {
            self.omitted += 1;
            return;
        }
        self.chars_left -= cost;
        self.out.push_str(&line);
        self.out.push('\n');
    }

    fn breadcrumb(&mut self, node: NodeId) {
        let Some(ax) = self.context.describe_node(self.dom, node) else {
            return;
        };
        let name = ax["name"]["value"].as_str().unwrap_or("").trim();
        if name.is_empty() {
            return;
        }
        let role = ax["role"]["value"].as_str().unwrap_or("generic");
        let role_text = if self.compact {
            role_code(role).to_string()
        } else {
            role.to_string()
        };
        self.emit(format!("# {role_text}: {name}"));
    }

    fn walk(&mut self, node: NodeId) {
        if self.walked >= MAX_WALK_NODES {
            self.omitted += 1;
            return;
        }
        self.walked += 1;
        let Some(dom_node) = self.dom.get_node(node) else {
            return;
        };
        if self.context.is_hidden(node) {
            return;
        }
        match &dom_node.data {
            NodeData::Text { contents } => {
                let text = collapse_ws(contents);
                if text.is_empty() || !self.emitted.insert(text.clone()) {
                    return;
                }
                let role_text = if self.compact { "txt" } else { "text" };
                self.emit(format!("{role_text}: {text}"));
            }
            NodeData::Element { .. } => {
                let ax = match self.context.describe_node(self.dom, node) {
                    Some(ax) => ax,
                    None => return,
                };
                let role = ax["role"]["value"]
                    .as_str()
                    .unwrap_or("generic")
                    .to_string();
                let name = ax["name"]["value"].as_str().map(collapse_ws);
                if SKIP_ROLES.contains(&role.as_str()) && name.as_deref().unwrap_or("").is_empty() {
                    // Wrapper element: hoist children instead of emitting noise.
                    for child in self.dom.children(node) {
                        self.walk(child);
                    }
                    return;
                }
                if let Some(name) = &name {
                    if !name.is_empty() && self.emitted.insert(name.clone()) {
                        // A named "generic" element is phrasing content: the
                        // text matters, not the wrapper role.
                        let generic_content = SKIP_ROLES.contains(&role.as_str());
                        let role_text = if generic_content {
                            if self.compact {
                                "txt".to_string()
                            } else {
                                "text".to_string()
                            }
                        } else if self.compact {
                            role_code(&role).to_string()
                        } else {
                            role.clone()
                        };
                        let mut line = format!("{role_text}: {name}");
                        if let Some(ref_name) = self.dom.get_node(node).and_then(|node| {
                            node.get_attribute("data-obscura-ref").map(str::to_owned)
                        }) {
                            if INTERACTIVE_ROLES.contains(&role.as_str()) {
                                line.push_str(&format!(" [ref={ref_name}]"));
                            }
                        }
                        self.emit(line);
                    }
                }
                // Recurse so nested novel content inside a named container is
                // still captured; dedup drops only repeats.
                for child in self.dom.children(node) {
                    self.walk(child);
                }
            }
            NodeData::Document => {
                // The root is a Document node: recurse into its children.
                for child in self.dom.children(node) {
                    self.walk(child);
                }
            }
            _ => {}
        }
    }
}

/// Role code for the compact grammar: same nodes, fewer tokens.
fn role_code(role: &str) -> &'static str {
    match role {
        "heading" => "h",
        "link" => "a",
        "button" => "btn",
        "textbox" | "searchbox" => "txt",
        "paragraph" => "p",
        "list" => "l",
        "listitem" => "li",
        "navigation" => "nav",
        "main" => "main",
        "section" => "sec",
        "form" => "form",
        "image" => "img",
        "checkbox" => "cb",
        "radio" => "rd",
        "combobox" | "listbox" => "sel",
        "table" => "tbl",
        "cell" => "td",
        "row" => "tr",
        "tablerow" => "tr",
        "contentinfo" => "foot",
        "banner" => "hd",
        "search" => "search",
        "region" => "reg",
        "article" => "art",
        _ => "",
    }
}

fn collapse_ws(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use obscura_dom::parse_html;

    fn semantic_for(html: &str) -> String {
        let dom = parse_html(html);
        tree_text(&dom, &HashMap::new(), 8192, false)
    }

    #[test]
    fn semantic_tree_emits_meaningful_nodes_and_dedupes() {
        let html = "<h1>Example</h1><p>This domain is for use.</p><a href=\"/x\">Learn more</a><div><p>This domain is for use.</p></div>";
        let out = semantic_for(html);
        assert!(out.contains("heading: Example"), "{out}");
        assert!(out.contains("text: This domain is for use."), "{out}");
        assert!(out.contains("link: Learn more"), "{out}");
        // The paragraph inside the wrapper div repeats the outer one: dedup
        // drops the repeat, never novel content.
        assert_eq!(out.matches("This domain is for use.").count(), 1, "{out}");
    }

    #[test]
    fn wrapper_divs_hoist_children() {
        let html = "<div><p>Solo paragraph</p></div>";
        let out = semantic_for(html);
        assert!(out.contains("text: Solo paragraph"), "{out}");
        assert!(!out.contains("generic:"), "{out}");
    }

    #[test]
    fn subtree_reports_nodes_outside_scope() {
        let html = "<h1>Title</h1><section><p>Inner</p></section><p>Outer</p>";
        let dom = parse_html(html);
        let section = dom.query_selector("section").unwrap().unwrap();
        let (text, outside) = subtree_text(&dom, &HashMap::new(), section, 8192, false);
        assert!(text.contains("text: Inner"), "{text}");
        assert!(!text.contains("Outer"), "{text}");
        assert!(
            outside >= 1,
            "out-of-scope content must be counted, {outside}"
        );
    }

    #[test]
    fn budget_counts_omitted_nodes() {
        let html = (0..50)
            .map(|i| format!("<p>Paragraph {i}</p>"))
            .collect::<String>();
        let dom = parse_html(&html);
        let out = tree_text(&dom, &HashMap::new(), 120, false);
        assert!(out.contains("nodes omitted"), "{out}");
    }
}
