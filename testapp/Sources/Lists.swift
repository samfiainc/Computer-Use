import AppKit

/// `table`: 100 rows x 2 columns ("#", "Name"), fixed 20-point rows, single selection.
final class TableController: NSObject, NSTableViewDataSource, NSTableViewDelegate {
    static let rowCount = 100
    static let rowHeight: CGFloat = 20
    static let headerHeight: CGFloat = 24
    let font: NSFont

    init(font: NSFont) { self.font = font }

    static func name(_ row: Int) -> String { "Row \(row)" }

    func numberOfRows(in tableView: NSTableView) -> Int { Self.rowCount }

    func tableView(_ tableView: NSTableView, viewFor tableColumn: NSTableColumn?, row: Int) -> NSView? {
        guard let col = tableColumn?.identifier else { return nil }
        let f = (tableView.makeView(withIdentifier: col, owner: nil) as? NSTextField) ?? {
            let t = NSTextField(labelWithString: "")
            t.identifier = col
            t.font = font
            return t
        }()
        f.stringValue = col.rawValue == "index" ? "\(row)" : Self.name(row)
        f.setAccessibilityIdentifier("table_\(col.rawValue)_\(row)")
        return f
    }

    func tableViewSelectionDidChange(_ notification: Notification) {
        guard let tv = notification.object as? NSTableView else { return }
        let row = tv.selectedRow
        Journal.shared.log("action", ["id": "table", "value": row, "name": row >= 0 ? Self.name(row) : NSNull()])
    }

    @objc func doubleClicked(_ sender: NSTableView) {
        Journal.shared.log("table_double_click", ["id": "table", "row": sender.clickedRow])
    }
}

/// Tree for `outline`: 20 groups x 4 items; item 0 of every group has 2 leaves.
final class OutlineNode {
    let title: String
    let key: String
    let path: String
    let children: [OutlineNode]
    init(title: String, key: String, path: String, children: [OutlineNode]) {
        self.title = title; self.key = key; self.path = path; self.children = children
    }
}

final class OutlineController: NSObject, NSOutlineViewDataSource, NSOutlineViewDelegate {
    static let groupCount = 20
    let font: NSFont
    let roots: [OutlineNode]

    init(font: NSFont) {
        self.font = font
        roots = (0..<Self.groupCount).map { g in
            let gTitle = "Group \(g)"
            let items = (0..<4).map { i -> OutlineNode in
                let iTitle = "Item \(g).\(i)"
                let leaves = i == 0 ? (0..<2).map { l in
                    OutlineNode(title: "Leaf \(g).\(i).\(l)", key: "g\(g)_i\(i)_l\(l)",
                                path: "\(gTitle)/\(iTitle)/Leaf \(g).\(i).\(l)", children: [])
                } : []
                return OutlineNode(title: iTitle, key: "g\(g)_i\(i)", path: "\(gTitle)/\(iTitle)", children: leaves)
            }
            return OutlineNode(title: gTitle, key: "g\(g)", path: gTitle, children: items)
        }
    }

    func outlineView(_ outlineView: NSOutlineView, numberOfChildrenOfItem item: Any?) -> Int {
        (item as? OutlineNode)?.children.count ?? roots.count
    }

    func outlineView(_ outlineView: NSOutlineView, child index: Int, ofItem item: Any?) -> Any {
        (item as? OutlineNode)?.children[index] ?? roots[index]
    }

    func outlineView(_ outlineView: NSOutlineView, isItemExpandable item: Any) -> Bool {
        !((item as? OutlineNode)?.children.isEmpty ?? true)
    }

    func outlineView(_ outlineView: NSOutlineView, viewFor tableColumn: NSTableColumn?, item: Any) -> NSView? {
        guard let node = item as? OutlineNode else { return nil }
        let ident = NSUserInterfaceItemIdentifier("outline_cell")
        let f = (outlineView.makeView(withIdentifier: ident, owner: nil) as? NSTextField) ?? {
            let t = NSTextField(labelWithString: "")
            t.identifier = ident
            t.font = font
            return t
        }()
        f.stringValue = node.title
        f.setAccessibilityIdentifier("outline_\(node.key)")
        return f
    }

    func outlineViewSelectionDidChange(_ notification: Notification) {
        guard let ov = notification.object as? NSOutlineView else { return }
        let node = ov.item(atRow: ov.selectedRow) as? OutlineNode
        Journal.shared.log("action", ["id": "outline", "value": JSON.opt(node?.path), "row": ov.selectedRow])
    }

    func outlineViewItemDidExpand(_ notification: Notification) {
        let node = notification.userInfo?["NSObject"] as? OutlineNode
        Journal.shared.log("outline_expand", ["id": "outline", "item": JSON.opt(node?.path)])
    }

    func outlineViewItemDidCollapse(_ notification: Notification) {
        let node = notification.userInfo?["NSObject"] as? OutlineNode
        Journal.shared.log("outline_collapse", ["id": "outline", "item": JSON.opt(node?.path)])
    }

    /// Paths of expanded items, in row order.
    func expanded(_ ov: NSOutlineView) -> [String] {
        (0..<ov.numberOfRows).compactMap { r in
            guard let n = ov.item(atRow: r) as? OutlineNode, ov.isItemExpanded(n) else { return nil }
            return n.path
        }
    }
}
