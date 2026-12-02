//! The classes a class holds in its members: `get invoices(): Invoices`,
//! or `invoices = new Invoices(this)`.
//!
//! A client built from classes gives each group of operations a class and
//! reaches it through a member of another: `client.billing.invoices
//! .list()` goes through `billing` and `invoices`, whatever their classes
//! are called. A generator that meets two groups of one name numbers the
//! second class (`Invoices2`), so only the members say how a caller names
//! a class.

use tree_sitter::Node;

use super::Walk;

/// A member of a class that holds an instance of another class.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub struct HeldClass {
    /// The class with the member.
    pub holder: String,
    /// The member's name, as the code writes it.
    pub member: String,
    /// The class of what the member holds.
    pub class: String,
}

impl Walk<'_> {
    /// Records the members of the class `node` that hold another class: a
    /// getter or a field with a class for its type, or one given a `new`
    /// instance.
    pub(super) fn hold_classes(&mut self, node: Node<'_>) {
        let (Some(name), Some(body)) = (
            node.child_by_field_name("name"),
            node.child_by_field_name("body"),
        ) else {
            return;
        };
        let holder = self.text(name).to_owned();
        for member in Self::children(body) {
            let is_getter = member.kind() == "method_definition" && has_token(member, "get");
            if !is_getter && member.kind() != "public_field_definition" {
                continue;
            }
            let Some(member_name) = member.child_by_field_name("name") else {
                continue;
            };
            let typed = member
                .child_by_field_name("return_type")
                .or_else(|| member.child_by_field_name("type"))
                .and_then(|annotation| self.class_named_by(annotation));
            let made = || {
                let within = member
                    .child_by_field_name("value")
                    .or_else(|| member.child_by_field_name("body"))?;
                self.class_made_in(within)
            };
            let Some(class) = typed.or_else(made) else {
                continue;
            };
            self.facts.held_classes.push(HeldClass {
                holder: holder.clone(),
                member: self.text(member_name).to_owned(),
                class,
            });
        }
    }

    /// The class a type annotation names, when it names one and nothing
    /// else: `Invoices` for `: Invoices`, and for `: API.Invoices`.
    fn class_named_by(&self, annotation: Node<'_>) -> Option<String> {
        let named = Self::children(annotation).into_iter().next()?;
        match named.kind() {
            "type_identifier" => Some(self.text(named).to_owned()),
            "nested_type_identifier" => named
                .child_by_field_name("name")
                .map(|name| self.text(name).to_owned()),
            _ => None,
        }
    }

    /// The class of the first `new` instance made in `node`.
    fn class_made_in(&self, node: Node<'_>) -> Option<String> {
        if node.kind() == "new_expression" {
            let constructor = node.child_by_field_name("constructor")?;
            return match constructor.kind() {
                "identifier" => Some(self.text(constructor).to_owned()),
                "member_expression" => constructor
                    .child_by_field_name("property")
                    .map(|property| self.text(property).to_owned()),
                _ => None,
            };
        }
        Self::children(node)
            .into_iter()
            .find_map(|child| self.class_made_in(child))
    }
}

/// Whether `node` has the keyword `token` among its children.
fn has_token(node: Node<'_>, token: &str) -> bool {
    let mut cursor = node.walk();
    node.children(&mut cursor)
        .any(|child| !child.is_named() && child.kind() == token)
}

#[cfg(test)]
mod tests {
    use lemma_syntax::Extractor;

    use crate::code::{CodeOptions, extract};

    fn held(source: &str) -> Vec<(String, String, String)> {
        let mut extractor = Extractor::new().unwrap();
        let facts = extract("sdk.ts", source, &CodeOptions::default(), &mut extractor).unwrap();
        facts
            .held_classes
            .into_iter()
            .map(|held| (held.holder, held.member, held.class))
            .collect()
    }

    fn holds(holder: &str, member: &str, class: &str) -> (String, String, String) {
        (holder.to_owned(), member.to_owned(), class.to_owned())
    }

    #[test]
    fn a_getter_holds_the_class_it_returns() {
        let source = "export class Audit extends Base {\n  private _invoices?: Invoices;\n  get invoices(): Invoices {\n    return this._invoices ??= new Invoices({ client: this.client });\n  }\n}\n\nexport class Sdk extends Base {\n  get invoices() {\n    return this._invoices ??= new Invoices2({ client: this.client });\n  }\n}\n";

        let found = held(source);

        assert_eq!(
            found,
            [
                holds("Audit", "_invoices", "Invoices"),
                holds("Audit", "invoices", "Invoices"),
                holds("Sdk", "invoices", "Invoices2"),
            ]
        );
    }

    #[test]
    fn a_field_holds_the_class_of_its_type_or_of_the_instance_it_is_given() {
        let source = "export class Sdk {\n  invoices: API.Invoices = new API.Invoices(this);\n  refunds = new Refunds(this);\n  retries = 3;\n  name: string = 'sdk';\n}\n";

        let found = held(source);

        assert_eq!(
            found,
            [
                holds("Sdk", "invoices", "Invoices"),
                holds("Sdk", "refunds", "Refunds"),
            ]
        );
    }

    #[test]
    fn a_method_that_is_no_getter_holds_nothing() {
        let source = "export class Sdk {\n  list(): Page {\n    return new Page(this.get('/v1/invoices'));\n  }\n}\n";

        assert_eq!(held(source), []);
    }
}
