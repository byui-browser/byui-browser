use html::parse_raw_html;
use js::{Realm, Value};
use webapis::{Document, register_document};

fn realm(markup: &str) -> Realm {
    let mut realm = Realm::new();
    register_document(
        &mut realm,
        Document::from_html_document(&parse_raw_html(markup.into())),
    )
    .unwrap();
    realm
}

fn assert_script(realm: &mut Realm, script: &str) {
    assert_eq!(
        realm.evaluate_script(script),
        Ok(Value::Boolean(true)),
        "{script}"
    );
}

#[test]
fn document_and_all_tree_nodes_inherit_node_and_event_target() {
    let mut realm = realm("<!doctype html><main id='p'>hello<!--comment--><b></b></main>");
    assert_script(
        &mut realm,
        "
        var p = document.getElementById('p');
        document instanceof Node && document instanceof Document &&
        p instanceof Node && p instanceof Element &&
        p.firstChild instanceof Node && document.firstChild instanceof Node &&
        document instanceof EventTarget && p instanceof EventTarget &&
        document.appendChild === p.appendChild &&
        document.addEventListener === p.addEventListener &&
        document.nodeType === Node.DOCUMENT_NODE &&
        document.firstChild.nodeType === Node.DOCUMENT_TYPE_NODE &&
        p.nodeType === Node.ELEMENT_NODE && p.nodeName === 'MAIN' &&
        p.firstChild.nodeName === '#text' && p.firstChild.nextSibling.nodeName === '#comment'
    ",
    );
}

#[test]
fn node_is_abstract_and_receiver_checks_reject_forged_nodes() {
    let mut realm = realm("<main id='p'></main>");
    assert_script(&mut realm, "
        var abstract = false; var bad = false;
        try { new Node(); } catch (error) { abstract = error.name === 'TypeError'; }
        try { document.appendChild({__nodeId: 0}); } catch (error) { bad = error.name === 'TypeError'; }
        abstract && bad
    ");
}

#[test]
fn child_nodes_is_a_stable_live_list_and_preserves_wrapper_identity() {
    let mut realm = realm("<main id='p'>hi<b id='b'></b></main>");
    assert_script(
        &mut realm,
        "
        var p = document.getElementById('p'); var list = p.childNodes;
        var text = list[0]; var b = document.getElementById('b');
        var initial = list === p.childNodes && list.length === 2 &&
            list.item(0) === text && list[1] === b && list.item(99) === null;
        p.removeChild(text);
        var live = list.length === 1 && list[0] === b && list[1] === undefined;
        p.insertBefore(text, b);
        initial && live && list[0] === text && text.parentNode === p &&
            text.parentElement === p && text.nextSibling === b &&
            b.previousSibling === text && p.lastChild === b &&
            document.ownerDocument === null && text.ownerDocument === document &&
            text.getRootNode() === document && document.isConnected
    ",
    );
}

#[test]
fn has_child_nodes_reports_current_children_without_arguments() {
    let mut realm = realm("<main id='parent'><span id='child'></span></main>");
    assert_script(
        &mut realm,
        "
        var parent = document.getElementById('parent');
        var child = document.getElementById('child');
        var text = document.createTextNode('text');
        var empty = document.createElement('aside');
        var initial = parent.hasChildNodes() === true &&
            child.hasChildNodes() === false &&
            text.hasChildNodes() === false &&
            empty.hasChildNodes() === false &&
            typeof parent.hasChildNodes === 'function';
        parent.removeChild(child);
        var afterRemoval = parent.hasChildNodes() === false &&
            child.hasChildNodes() === false;
        parent.appendChild(text);
        var afterAppend = parent.hasChildNodes() === true &&
            text.hasChildNodes() === false;
        parent.hasChildNodes('ignored') === true && initial &&
            afterRemoval && afterAppend
    ",
    );
}

#[test]
fn has_child_nodes_applies_to_documents_fragments_and_comments() {
    let mut realm = realm("<!doctype html><main></main>");
    assert_script(
        &mut realm,
        "
        var fragment = document.createDocumentFragment();
        var comment = document.createComment('comment');
        var empty = !fragment.hasChildNodes() && !comment.hasChildNodes() &&
            document.hasChildNodes();
        fragment.appendChild(comment);
        var populated = fragment.hasChildNodes() &&
            comment.hasChildNodes() === false;
        empty && populated
    ",
    );
}

#[test]
fn next_sibling_is_live_for_all_supported_node_kinds() {
    let mut realm = realm("<!doctype html><main id='p'>text<!--comment--><b id='b'></b></main>");
    assert_script(
        &mut realm,
        "
        var p = document.getElementById('p');
        var text = p.firstChild; var comment = text.nextSibling;
        var b = document.getElementById('b');
        var initial = document.firstChild.nextSibling === p &&
            text.nextSibling === comment && comment.nextSibling === b &&
            b.nextSibling === null && document.lastChild.nextSibling === null;
        p.removeChild(comment);
        var afterRemoval = text.nextSibling === b && comment.nextSibling === null;
        p.appendChild(comment);
        var afterAppend = b.nextSibling === comment && comment.nextSibling === null;
        var detached = document.createTextNode('detached');
        detached.nextSibling === null && initial && afterRemoval && afterAppend
    ",
    );
}

#[test]
fn previous_sibling_is_live_for_all_supported_node_kinds() {
    let mut realm = realm("<!doctype html><main id='p'>text<!--comment--><b id='b'></b></main>");
    assert_script(
        &mut realm,
        "
        var p = document.getElementById('p');
        var text = p.firstChild; var comment = text.nextSibling;
        var b = document.getElementById('b');
        var initial = document.firstChild.previousSibling === null &&
            p.previousSibling === document.firstChild &&
            text.previousSibling === null && comment.previousSibling === text &&
            b.previousSibling === comment;
        b.previousSibling = text;
        var readonly = b.previousSibling === comment;
        p.removeChild(comment);
        var afterRemoval = b.previousSibling === text && comment.previousSibling === null;
        p.appendChild(comment);
        var afterAppend = comment.previousSibling === b && text.previousSibling === null;
        var detached = document.createTextNode('detached');
        detached.previousSibling === null && initial && readonly && afterRemoval && afterAppend
    ",
    );
}

#[test]
fn previous_sibling_tracks_nodes_moved_between_parents() {
    let mut realm = realm(
        "<main id='left'>text<b id='left-last'></b></main><aside id='right'><i id='right-first'></i></aside>",
    );
    assert_script(
        &mut realm,
        "
        var left = document.getElementById('left');
        var right = document.getElementById('right');
        var text = left.firstChild;
        var leftLast = document.getElementById('left-last');
        var rightFirst = document.getElementById('right-first');
        var initial = document.previousSibling === null &&
            left.previousSibling === null && right.previousSibling === left &&
            text.previousSibling === null && leftLast.previousSibling === text &&
            rightFirst.previousSibling === null;
        right.appendChild(text);
        var afterMove = text.parentNode === right &&
            text.previousSibling === rightFirst && leftLast.previousSibling === null;
        right.removeChild(rightFirst);
        var afterRemoval = text.previousSibling === null && right.firstChild === text;
        initial && afterMove && afterRemoval
    ",
    );
}

#[test]
fn next_element_sibling_skips_non_elements_and_is_live() {
    let mut realm = realm(
        "<main id='p'>text<span id='first'></span><!--comment--><b id='second'></b><i id='third'></i></main>",
    );
    assert_script(
        &mut realm,
        "
        var p = document.getElementById('p');
        var text = p.firstChild;
        var first = document.getElementById('first');
        var comment = first.nextSibling;
        var second = document.getElementById('second');
        var third = document.getElementById('third');
        var initial = text.nextElementSibling === first &&
            first.nextElementSibling === second &&
            comment.nextElementSibling === second &&
            second.nextElementSibling === third &&
            third.nextElementSibling === null;
        p.removeChild(second);
        var afterRemoval = first.nextElementSibling === third &&
            comment.nextElementSibling === third && second.nextElementSibling === null;
        p.insertBefore(second, third);
        var afterReinsert = first.nextElementSibling === second &&
            second.nextElementSibling === third;
        first.nextElementSibling = third;
        var readonly = first.nextElementSibling === second;
        initial && afterRemoval && afterReinsert && readonly
    ",
    );
}

#[test]
fn next_element_sibling_is_not_exposed_on_non_document_type_parent_nodes() {
    let mut realm = realm("<!doctype html><main id='p'>text</main>");
    assert_script(
        &mut realm,
        "typeof document.nextElementSibling === 'undefined' &&
         typeof document.firstChild.nextElementSibling === 'undefined' &&
         document.getElementById('p').childNodes[0].nextElementSibling === null &&
         document.createElement('aside').nextElementSibling === null",
    );
}

#[test]
fn previous_element_sibling_skips_non_elements_and_is_live() {
    let mut realm = realm(
        "<main id='p'><i id='first'></i><!--comment--><b id='second'></b>text<i id='third'></i></main>",
    );
    assert_script(
        &mut realm,
        "
        var p = document.getElementById('p');
        var first = document.getElementById('first');
        var comment = first.nextSibling;
        var second = document.getElementById('second');
        var text = second.nextSibling;
        var third = document.getElementById('third');
        var initial = first.previousElementSibling === null &&
            comment.previousElementSibling === first &&
            second.previousElementSibling === first &&
            text.previousElementSibling === second &&
            third.previousElementSibling === second;
        p.removeChild(second);
        var afterRemoval = text.previousElementSibling === first &&
            third.previousElementSibling === first &&
            second.previousElementSibling === null;
        p.insertBefore(second, third);
        var afterReinsert = third.previousElementSibling === second;
        third.previousElementSibling = first;
        var readonly = third.previousElementSibling === second;
        initial && afterRemoval && afterReinsert && readonly
    ",
    );
}

#[test]
fn previous_element_sibling_is_not_exposed_on_non_document_type_parent_nodes() {
    let mut realm = realm("<!doctype html><main id='p'>text</main>");
    assert_script(
        &mut realm,
        "typeof document.previousElementSibling === 'undefined' &&
         typeof document.firstChild.previousElementSibling === 'undefined' &&
         document.getElementById('p').childNodes[0].previousElementSibling === null &&
         document.createElement('aside').previousElementSibling === null",
    );
}

#[test]
fn child_nodes_supports_node_list_iteration_and_custom_properties() {
    let mut realm = realm("<main id='p'>one<b id='b'></b></main>");
    assert_script(
        &mut realm,
        "
        var p = document.getElementById('p'); var list = p.childNodes;
        var seen = []; var same = true;
        function collect(node, index, collection) {
            seen.push(node.nodeName + ':' + index);
            same = same && collection === list;
        }
        list.forEach(collect);
        list.note = 'custom'; list.length = 99; list[0] = document.getElementById('b');
        seen.length === 2 && seen[0] === '#text:0' && seen[1] === 'B:1' &&
            same && list.note === 'custom' && list.length === 2 &&
            list[0].nodeName === '#text'
    ",
    );
}

#[test]
fn last_child_returns_the_final_node_and_updates_live() {
    let mut realm =
        realm("<main id='p'>first<!--middle--><b id='last'></b></main><aside id='empty'></aside>");
    assert_script(
        &mut realm,
        "
        var p = document.getElementById('p');
        var empty = document.getElementById('empty');
        var last = document.getElementById('last');
        var initial = p.lastChild === last && p.lastChild.nodeType === Node.ELEMENT_NODE;
        p.lastChild = p.firstChild;
        var unchanged = p.lastChild === last;
        p.removeChild(last);
        var comment = p.lastChild;
        p.removeChild(comment);
        var text = p.lastChild;
        p.removeChild(text);
        var detached = document.createElement('detached');
        var detachedChild = document.createTextNode('child');
        detached.appendChild(detachedChild);
        initial && unchanged && comment.nodeType === Node.COMMENT_NODE &&
            text.nodeType === Node.TEXT_NODE && p.lastChild === null && empty.lastChild === null &&
            text.lastChild === null && comment.lastChild === null &&
            detached.lastChild === detachedChild && detachedChild.lastChild === null
    ",
    );
}

#[test]
fn child_nodes_implements_the_node_list_iterators() {
    let mut realm = realm("<main id='p'>one<b id='b'></b></main>");
    assert_script(
        &mut realm,
        "
        var list = document.getElementById('p').childNodes;
        var interface = list instanceof NodeList;
        var names = ''; for (var node of list) { names = names + node.nodeName; }
        var keys = list.keys(); var entries = list.entries();
        var first = keys.next(); var second = entries.next();
        interface && names === '#textB' && first.value === 0 && !first.done &&
            second.value[0] === 0 && second.value[1] === list[0] &&
            list[Symbol.iterator]().next().value === list[0]
    ",
    );
}

#[test]
fn node_value_and_text_content_follow_node_kind_rules() {
    let mut realm = realm("<main id='p'>one<!--omit--><b>two</b></main>");
    assert_script(
        &mut realm,
        "
        var p = document.getElementById('p'); var text = p.firstChild;
        var comment = text.nextSibling;
        var initial = p.textContent === 'onetwo' && p.nodeValue === null &&
            document.textContent === null && document.nodeValue === null;
        text.nodeValue = 'changed'; comment.textContent = 'new';
        var changed = text.data === 'changed' && comment.data === 'new' &&
            p.textContent === 'changedtwo';
        p.nodeValue = 'ignored'; document.textContent = 'ignored';
        p.textContent = 'replacement';
        initial && changed && p.childNodes.length === 1 &&
            p.firstChild.nodeValue === 'replacement' && text.parentNode === null
    ",
    );
}

#[test]
fn normalize_merges_text_without_changing_first_text_identity() {
    let mut realm = realm("<main id='p'></main>");
    assert_script(
        &mut realm,
        "
        var p = document.getElementById('p');
        var a = document.createTextNode('a'); var empty = document.createTextNode('');
        var b = document.createTextNode('b'); var comment = document.createComment('x');
        var c = document.createTextNode('c');
        p.appendChild(a); p.appendChild(empty); p.appendChild(b);
        p.appendChild(comment); p.appendChild(c); p.normalize();
        p.childNodes.length === 3 && p.firstChild === a &&
            a.nodeValue === 'ab' && b.parentNode === null &&
            empty.parentNode === null && c.previousSibling === comment
    ",
    );
}

#[test]
fn clone_and_equality_copy_subtrees_without_copying_listeners() {
    let mut realm = realm("<main id='p'><b>hello</b></main>");
    assert_script(
        &mut realm,
        "
        var p = document.getElementById('p'); var calls = 0;
        function onCheck(event) { calls = calls + 1; }
        p.addEventListener('check', onCheck);
        var shallow = p.cloneNode(); var deep = p.cloneNode(true);
        deep.dispatchEvent(Event('check'));
        shallow.childNodes.length === 0 && deep !== p && p.isEqualNode(deep) &&
            !p.isSameNode(deep) && p.isSameNode(p) && !p.isEqualNode(null) &&
            deep.ownerDocument === document && deep.parentNode === null &&
            deep.firstChild !== p.firstChild && calls === 0
    ",
    );
}

#[test]
fn document_clone_owns_its_nodes_and_keeps_shared_node_methods() {
    let mut realm = realm("<!doctype html><main id='p'>hello</main>");
    assert_script(
        &mut realm,
        "
        var copy = document.cloneNode(true);
        copy !== document && copy instanceof Node && document.isEqualNode(copy) &&
            copy.ownerDocument === null && copy.childNodes.length === 2 &&
            copy.lastChild.ownerDocument === copy && copy.appendChild === document.appendChild &&
            copy.lastChild.textContent === 'hello'
    ",
    );
}

#[test]
fn node_mutations_move_nodes_and_fail_without_changing_the_tree() {
    let mut realm = realm("<main id='p'><a id='a'></a><b id='b'></b></main>");
    assert_script(&mut realm, "
        var p = document.getElementById('p'); var a = document.getElementById('a');
        var b = document.getElementById('b'); var hierarchy = false; var notfound = false;
        try { a.appendChild(p); } catch(error) { hierarchy = error.name === 'HierarchyRequestError'; }
        try { document.removeChild(a); } catch(error) { notfound = error.name === 'NotFoundError'; }
        var unchanged = p.firstChild === a && p.lastChild === b;
        p.insertBefore(b, a);
        var moved = p.firstChild === b && p.lastChild === a;
        var replaced = p.replaceChild(b, a) === a;
        hierarchy && notfound && unchanged && moved && replaced &&
            p.childNodes.length === 1 && a.parentNode === null &&
            p.replaceChild(b, b) === b && p.insertBefore(b, b) === b &&
            b.contains(b) && p.contains(b) && !b.contains(p) &&
            document.compareDocumentPosition(b) === 20
    ");
}

#[test]
fn insert_before_expands_fragments_and_validates_the_reference() {
    let mut realm = realm("<main id='p'><tail id='tail'></tail></main>");
    assert_script(
        &mut realm,
        "
        var p = document.getElementById('p');
        var tail = document.getElementById('tail');
        var fragment = document.createDocumentFragment();
        var first = document.createElement('first');
        var text = document.createTextNode('text');
        fragment.appendChild(first); fragment.appendChild(text);
        var returned = p.insertBefore(fragment, tail);
        var inserted = returned === fragment && fragment.childNodes.length === 0 &&
            p.childNodes.length === 3 && p.firstChild === first &&
            first.nextSibling === text && text.nextSibling === tail &&
            first.parentNode === p && text.parentNode === p;
        var detached = document.createElement('detached');
        var unchanged = false;
        try { p.insertBefore(detached, document.createElement('missing')); }
        catch (error) { unchanged = error.name === 'NotFoundError'; }
        inserted && unchanged && p.lastChild === tail && detached.parentNode === null
    ",
    );
}

#[test]
fn insert_before_appends_with_null_and_rejects_invalid_fragments_atomically() {
    let mut realm =
        realm("<main id='p'><first id='first'></first></main><aside id='other'></aside>");
    assert_script(
        &mut realm,
        "
        var p = document.getElementById('p');
        var first = document.getElementById('first');
        var other = document.getElementById('other');
        var moved = p.insertBefore(first, null) === first &&
            p.lastChild === first && first.parentNode === p;
        var fragment = document.createDocumentFragment();
        fragment.appendChild(document.createElement('a'));
        fragment.appendChild(document.createElement('b'));
        var rejected = false;
        try { document.insertBefore(fragment, other); }
        catch (error) { rejected = error.name === 'HierarchyRequestError'; }
        moved && rejected && fragment.childNodes.length === 2 &&
            document.lastChild === other && other.parentNode === document
    ",
    );
}

#[test]
fn remove_child_matches_dom_return_errors_and_reuses_the_removed_node() {
    let mut realm = realm("<main id='p'><b id='child'></b></main><aside id='other'></aside>");
    assert_script(
        &mut realm,
        "
        var p = document.getElementById('p');
        var child = document.getElementById('child');
        var other = document.getElementById('other');
        var calls = 0;
        child.addEventListener('check', function() { calls = calls + 1; });
        var returned = p.removeChild(child);
        var removed = returned === child && child.parentNode === null &&
            p.childNodes.length === 0 && !child.isConnected;
        child.dispatchEvent(Event('check'));
        var reusable = other.appendChild(child) === child && child.parentNode === other &&
            child.isConnected && calls === 1;
        var notFound = false;
        try { p.removeChild(child); } catch (error) {
            notFound = error.name === 'NotFoundError';
        }
        var nullError = false;
        try { other.removeChild(null); } catch (error) {
            nullError = error.name === 'TypeError';
        }
        removed && reusable && notFound && nullError
    ",
    );
}

#[test]
fn remove_child_rejects_a_node_from_another_document_as_not_found() {
    let mut realm = realm("<main id='p'></main>");
    assert_script(
        &mut realm,
        "
        var p = document.getElementById('p');
        var child = document.createElement('child');
        var other = document.cloneNode(true);
        var foreign = other.lastChild;
        var notFound = false;
        try { p.removeChild(foreign); } catch (error) {
            notFound = error.name === 'NotFoundError';
        }
        notFound
    ",
    );
}

#[test]
fn replace_child_expands_fragments_and_returns_the_removed_node() {
    let mut realm = realm("<main id='p'><old id='old'></old><tail></tail></main>");
    assert_script(
        &mut realm,
        "
        var p = document.getElementById('p');
        var old = document.getElementById('old');
        var fragment = document.createDocumentFragment();
        var first = document.createElement('first');
        var text = document.createTextNode('text');
        fragment.appendChild(first);
        fragment.appendChild(text);
        var returned = p.replaceChild(fragment, old);
        returned === old && old.parentNode === null &&
            fragment.childNodes.length === 0 &&
            p.childNodes.length === 3 && p.firstChild === first &&
            first.nextSibling === text && text.nextSibling === p.lastChild &&
            first.parentNode === p && text.parentNode === p
    ",
    );
}

#[test]
fn replace_child_rejects_invalid_document_content_without_mutation() {
    let mut realm = realm("<main id='p'><old id='old'></old></main>");
    assert_script(
        &mut realm,
        "
        var p = document.getElementById('p');
        var old = document.getElementById('old');
        var text = document.createTextNode('invalid');
        var rejected = false;
        try { document.replaceChild(text, p); } catch (error) {
            rejected = error.name === 'HierarchyRequestError';
        }
        rejected && document.lastChild === p && old.parentNode === p
    ",
    );
}

#[test]
fn document_mutation_enforces_doctype_order_and_disallows_text() {
    let mut realm = realm("<!doctype html><main id='p'></main>");
    assert_script(&mut realm, "
        var doctype = document.firstChild; var main = document.lastChild;
        var order = false; var text = false;
        try { document.appendChild(doctype); } catch(error) { order = error.name === 'HierarchyRequestError'; }
        try { document.appendChild(document.createTextNode('bad')); } catch(error) { text = error.name === 'HierarchyRequestError'; }
        order && text && document.firstChild === doctype && document.lastChild === main
    ");
}

#[test]
fn append_child_moves_fragment_children_and_returns_the_empty_fragment() {
    let mut realm = realm("<main id='p'></main>");
    assert_script(
        &mut realm,
        "
        var p = document.getElementById('p');
        var fragment = document.createDocumentFragment();
        var first = document.createElement('section');
        var text = document.createTextNode('hello');
        fragment.appendChild(first).appendChild(text);
        var returned = p.appendChild(fragment);
        returned === fragment && fragment.nodeType === Node.DOCUMENT_FRAGMENT_NODE &&
            fragment.childNodes.length === 0 && p.childNodes.length === 1 &&
            p.firstChild === first && first.firstChild === text &&
            first.parentNode === p && text.parentNode === first
    ",
    );
}

#[test]
fn append_child_rejects_invalid_fragment_contents_without_mutation() {
    let mut realm = realm("<main id='p'></main>");
    assert_script(
        &mut realm,
        "
        var p = document.getElementById('p');
        var fragment = document.createDocumentFragment();
        fragment.appendChild(document.createElement('a'));
        fragment.appendChild(document.createElement('b'));
        var rejected = false;
        try { document.appendChild(fragment); } catch (error) {
            rejected = error.name === 'HierarchyRequestError';
        }
        rejected && fragment.childNodes.length === 2 && document.childNodes.length === 1 &&
            document.lastChild === p
    ",
    );
}

#[test]
fn namespace_and_base_uri_queries_use_the_associated_document() {
    let mut realm = realm("<main id='p' xmlns:example='urn:example'>text</main>");
    assert_script(
        &mut realm,
        "
        var p = document.getElementById('p');
        p.lookupNamespaceURI(null) === 'http://www.w3.org/1999/xhtml' &&
            p.isDefaultNamespace('http://www.w3.org/1999/xhtml') &&
            p.lookupNamespaceURI('example') === 'urn:example' &&
            p.firstChild.lookupPrefix('urn:example') === 'example' &&
            document.baseURI === 'about:blank' && p.baseURI === document.baseURI &&
            p.lookupNamespaceURI('missing') === null && p.lookupPrefix('urn:missing') === null
    ",
    );
}

#[test]
fn cross_document_checks_do_not_confuse_equal_arena_indices() {
    let mut realm = realm("<main id='p'>hello</main>");
    assert_script(&mut realm, "
        var copy = document.cloneNode(true); var p = document.getElementById('p');
        var other = copy.lastChild; var rejected = false;
        try { p.appendChild(other); } catch(error) { rejected = error.name === 'NotSupportedError'; }
        rejected && p !== other && p.isEqualNode(other) && !p.contains(other) &&
            (p.compareDocumentPosition(other) & Node.DOCUMENT_POSITION_DISCONNECTED) !== 0
    ");
}

#[test]
fn node_constants_are_read_only_and_real_prototype_methods_accept_other_nodes() {
    let mut realm = realm("<main id='p'><b id='b'></b></main>");
    assert_script(
        &mut realm,
        "
        var p = document.getElementById('p'); var b = document.getElementById('b');
        Node.ELEMENT_NODE = 99; Node.prototype.TEXT_NODE = 99;
        p.ELEMENT_NODE = 99;
        p.borrowed = Node.prototype.contains;
        var borrowed = p.borrowed(b);
        var invalid = false;
        var fake = {contains: Node.prototype.contains};
        try { fake.contains(b); } catch(error) { invalid = error.name === 'TypeError'; }
        borrowed && invalid && Node.ELEMENT_NODE === 1 &&
            Node.prototype.TEXT_NODE === 3 && p.ELEMENT_NODE === 1
    ",
    );
}

#[test]
fn document_and_event_target_constructors_preserve_inheritance() {
    let mut realm = realm("<main></main>");
    assert_script(
        &mut realm,
        "
        var doc = new Document(); var target = new EventTarget();
        var calls = 0;
        function listener(event) { calls = calls + 1; }
        target.addEventListener('check', listener);
        target.dispatchEvent(Event('check'));
        target.removeEventListener('check', listener);
        target.dispatchEvent(Event('check'));
        doc instanceof Document && doc instanceof Node && doc.ownerDocument === null &&
            doc.childNodes.length === 0 && doc.baseURI === 'about:blank' &&
            target instanceof EventTarget && !(target instanceof Node) && calls === 1
    ",
    );
}

#[test]
fn text_node_events_use_live_wrappers_and_detached_trees_do_not_reach_document() {
    let mut realm = realm("<main id='p'>hello</main>");
    assert_script(&mut realm, "
        var p = document.getElementById('p'); var text = p.firstChild;
        var parentSeen = false; var documentSeen = false; var docCalls = 0;
        function parentListener(event) { parentSeen = event.currentTarget === p && event.target === text; }
        function documentListener(event) { documentSeen = event.currentTarget === document; docCalls = docCalls + 1; }
        p.addEventListener('check', parentListener);
        document.addEventListener('check', documentListener);
        text.dispatchEvent(Event('check', {bubbles: true}));
        p.removeChild(text);
        text.dispatchEvent(Event('check', {bubbles: true}));
        parentSeen && documentSeen && docCalls === 1 && window.Node === Node &&
            p.lookupNamespaceURI('xml') === 'http://www.w3.org/XML/1998/namespace'
    ");
}

#[test]
fn registering_another_document_preserves_realm_node_interfaces() {
    let mut realm = realm("<main id='old'></main>");
    realm
        .evaluate_script("var OldNode = Node; var old = document.getElementById('old');")
        .unwrap();
    register_document(&mut realm, Document::new()).unwrap();
    assert_script(
        &mut realm,
        "OldNode === Node && old instanceof Node && document instanceof Node && old.ownerDocument !== document",
    );
}

#[test]
fn required_nullable_node_arguments_must_still_be_present() {
    let mut realm = realm("<main></main>");
    assert_script(&mut realm, "
        var containsError = false; var namespaceError = false; var equalityError = false;
        try { document.contains(); } catch(error) { containsError = error.name === 'TypeError'; }
        try { document.lookupNamespaceURI(); } catch(error) { namespaceError = error.name === 'TypeError'; }
        try { document.isEqualNode(); } catch(error) { equalityError = error.name === 'TypeError'; }
        containsError && namespaceError && equalityError && !document.contains(undefined)
    ");
}
