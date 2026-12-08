//! DOM-side enforcement complementing the per-request document policy.

use net::{DocumentPolicy, RequestDestination, Url};

/// Removes active local-file HTML and inline constructs forbidden by CSP.
/// Static file documents retain text and layout markup but cannot initiate
/// navigation, embed documents, execute code, or request subresources.
pub(crate) fn sanitize_html(source: &str, url: &Url, policy: Option<&DocumentPolicy>) -> String {
    // Preserve source text when no restrictions apply, including script text.
    if url.scheme() != "file"
        && policy.is_none_or(|policy| {
            crate::document_policy::allows_inline_attribute(policy, RequestDestination::Script)
                && crate::document_policy::allows_inline_attribute(
                    policy,
                    RequestDestination::Style,
                )
                && crate::document_policy::allows_inline(policy, RequestDestination::Style)
                && !crate::document_policy::restricts_base_url(policy)
        })
    {
        return source.to_owned();
    }
    let mut document = html::parse_raw_html(source);
    sanitize_document(&mut document, url, policy);
    document.inner_html()
}

pub(crate) fn sanitize_document(
    document: &mut html::HTMLDocument,
    url: &Url,
    policy: Option<&DocumentPolicy>,
) {
    let local = url.scheme() == "file";
    let inline_script = !local
        && policy.is_none_or(|policy| {
            crate::document_policy::allows_inline_attribute(policy, RequestDestination::Script)
        });
    let inline_style = policy.is_none_or(|policy| {
        crate::document_policy::allows_inline_attribute(policy, RequestDestination::Style)
    });
    let style_elements = policy.is_none_or(|policy| {
        crate::document_policy::allows_inline(policy, RequestDestination::Style)
    });
    let base_policy = policy.filter(|policy| crate::document_policy::restricts_base_url(policy));
    if !local && inline_script && inline_style && style_elements && base_policy.is_none() {
        return;
    }
    let mut removed = Vec::new();
    for index in 0..document.get_nodes_count() {
        let id = html::NodeID::new(index);
        let Some(node) = document.get_mut_node(id) else {
            continue;
        };
        let html::NodeKind::Element(element) = node.get_mut_kind() else {
            continue;
        };
        let tag = element.get_name().to_ascii_lowercase();
        if (!style_elements && tag == "style")
            || (local
                && (element.get_namespace() != &html::Namespace::Html
                    || matches!(
                        tag.as_str(),
                        "script"
                            | "iframe"
                            | "frame"
                            | "frameset"
                            | "object"
                            | "embed"
                            | "applet"
                            | "base"
                            | "meta"
                            | "link"
                            | "audio"
                            | "video"
                            | "source"
                            | "track"
                    )))
        {
            removed.push(id);
        }
        let attributes = element
            .get_attributes()
            .iter()
            .filter(|attribute| {
                let name = attribute.get_name().to_ascii_lowercase();
                if !inline_script && name.starts_with("on") {
                    return false;
                }
                if !inline_style && name == "style" {
                    return false;
                }
                // CSP `base-uri`: a disallowed `<base href>` leaves the
                // document URL as the base URL.
                if tag == "base"
                    && name == "href"
                    && let Some(policy) = base_policy
                    && !url
                        .join(attribute.get_value().trim())
                        .is_ok_and(|base| crate::document_policy::allows_base_url(policy, &base))
                {
                    return false;
                }
                if local
                    && matches!(
                        name.as_str(),
                        "href"
                            | "xlink:href"
                            | "src"
                            | "srcset"
                            | "srcdoc"
                            | "action"
                            | "formaction"
                            | "poster"
                            | "background"
                            | "ping"
                            | "data"
                            | "codebase"
                            | "manifest"
                    )
                {
                    return false;
                }
                // javascript: navigation executes inline code rather than fetching.
                if !inline_script
                    && matches!(
                        name.as_str(),
                        "href" | "xlink:href" | "action" | "formaction"
                    )
                {
                    let value: String = attribute
                        .get_value()
                        .chars()
                        .filter(|c| !c.is_ascii_control())
                        .collect();
                    if value.trim().to_ascii_lowercase().starts_with("javascript:") {
                        return false;
                    }
                }
                true
            })
            .cloned()
            .collect();
        element.set_attributes(attributes);
    }
    for id in removed {
        document.remove(id);
    }
}
