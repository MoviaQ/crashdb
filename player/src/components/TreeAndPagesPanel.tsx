import { useState } from "react";
import type { DiskPageState, PlayerSnapshot } from "../engine/types";
import { LayersIcon } from "./Icons";

interface TreeAndPagesPanelProps {
  readonly snapshot: PlayerSnapshot;
}

const ROLE_LABELS: Record<DiskPageState["role"], string> = {
  root: "Active root",
  active: "Active leaf",
  staging: "Copy-on-write staging",
  obsolete: "Old version (freeable)",
  cleared: "Cleared",
};

export function TreeAndPagesPanel({ snapshot }: TreeAndPagesPanelProps) {
  const { superblocks, activeSuperblockSlot, pages, tree } = snapshot;
  const [selectedPageId, setSelectedPageId] = useState<number | null>(null);
  const [showHistoryKeys, setShowHistoryKeys] = useState(false);

  const pageMap = new Map<number, DiskPageState>(
    pages.map((p) => [p.pageId, p]),
  );

  const effectiveSelectedId =
    selectedPageId !== null && pageMap.has(selectedPageId)
      ? selectedPageId
      : (tree.rootPageId ?? pages[0]?.pageId ?? null);

  const selectedPage =
    effectiveSelectedId === null ? undefined : pageMap.get(effectiveSelectedId);

  const rootPage =
    tree.rootPageId === null ? undefined : pageMap.get(tree.rootPageId);

  return (
    <section className="panel panel-disk" aria-labelledby="disk-heading">
      <div className="panel-header">
        <div className="panel-title-wrap">
          <LayersIcon width={18} height={18} />
          <h2 id="disk-heading">B+ Tree &amp; Disk Pages</h2>
          <span className="file-chip mono">data.db</span>
        </div>
        <span className="durability-tag is-durable">Permanent after fsync</span>
      </div>

      <div className="superblock-grid" aria-label="Superblock slots">
        {([0, 1] as const).map((slotIndex) => {
          const sb = superblocks[slotIndex];
          const isActive = activeSuperblockSlot === slotIndex;
          return (
            <div
              key={slotIndex}
              className={`sb-slot ${isActive ? "is-active" : ""} ${sb && !sb.synced ? "is-unsynced" : ""}`}
            >
              <div className="sb-head">
                <span className="sb-name mono">Superblock #{slotIndex}</span>
                {isActive && <span className="mini-badge is-durable">Active</span>}
                {sb && !sb.synced && (
                  <span className="mini-badge is-volatile">Unsynced</span>
                )}
              </div>
              {sb ? (
                <div className="sb-values mono">
                  <span>gen {sb.generation}</span>
                  <span>root → page #{sb.root}</span>
                </div>
              ) : (
                <div className="sb-empty">Not written yet</div>
              )}
            </div>
          );
        })}
      </div>

      <div className="tree-stage" aria-label="Active B+ tree structure">
        {rootPage ? (
          <div className="tree-diagram">
            <div className="tree-root-row">
              <button
                type="button"
                className={`tree-node node-root ${effectiveSelectedId === rootPage.pageId ? "is-selected" : ""}`}
                onClick={() => setSelectedPageId(rootPage.pageId)}
              >
                <div className="node-top">
                  <span className="mono">Page #{rootPage.pageId}</span>
                  <span className="node-kind">
                    {rootPage.kind === "internal" ? "Internal root" : "Leaf root"}
                  </span>
                </div>
                {rootPage.kind === "internal" ? (
                  <div className="node-separators mono">
                    {rootPage.keys.map((k, idx) => (
                      <span key={`${k}-${idx}`} className="sep-pill">
                        {k === "" ? "−∞" : k}
                      </span>
                    ))}
                  </div>
                ) : (
                  <div className="node-summary">
                    {rootPage.userKeys.length} user keys
                    {rootPage.historyKeyCount > 0
                      ? ` · ${rootPage.historyKeyCount} history`
                      : ""}
                  </div>
                )}
              </button>
            </div>

            {rootPage.kind === "internal" && tree.branches.length > 0 && (
              <>
                <div className="tree-connector" aria-hidden="true" />
                <div className="tree-leaves-grid">
                  {tree.branches.map((branch, idx) => {
                    const leafId = branch.leafPageIds[0];
                    const leaf =
                      leafId === undefined ? undefined : pageMap.get(leafId);
                    return (
                      <div key={`${branch.separator}-${idx}`} className="tree-branch">
                        <span className="branch-range mono">
                          {branch.separator}
                        </span>
                        {leaf ? (
                          <button
                            type="button"
                            className={`tree-node node-leaf ${effectiveSelectedId === leaf.pageId ? "is-selected" : ""}`}
                            onClick={() => setSelectedPageId(leaf.pageId)}
                          >
                            <div className="node-top">
                              <span className="mono">Page #{leaf.pageId}</span>
                              <span className="node-kind">Leaf</span>
                            </div>
                            <div className="node-summary">
                              {leaf.userKeys.length} keys
                              {leaf.historyKeyCount > 0
                                ? ` + ${leaf.historyKeyCount} hist`
                                : ""}
                            </div>
                            {leaf.userKeys.length > 0 && (
                              <div className="node-key-preview mono">
                                {leaf.userKeys[0]}
                                {leaf.userKeys.length > 1
                                  ? ` … ${leaf.userKeys[leaf.userKeys.length - 1]}`
                                  : ""}
                              </div>
                            )}
                          </button>
                        ) : (
                          <div className="tree-node node-placeholder">
                            Unloaded leaf
                          </div>
                        )}
                      </div>
                    );
                  })}
                </div>
              </>
            )}

            {tree.stagingPageIds.length > 0 && (
              <div className="staging-strip">
                <span className="staging-label">
                  Copy-on-write new pages (old tree still intact):
                </span>
                <div className="staging-pills">
                  {tree.stagingPageIds.map((pid) => {
                    const p = pageMap.get(pid);
                    return (
                      <button
                        key={pid}
                        type="button"
                        className={`page-pill role-staging ${effectiveSelectedId === pid ? "is-selected" : ""}`}
                        onClick={() => setSelectedPageId(pid)}
                      >
                        <span className="mono">Page #{pid}</span>
                        <span>{p?.kind ?? "page"}</span>
                      </button>
                    );
                  })}
                </div>
              </div>
            )}
          </div>
        ) : (
          <p className="empty-hint">
            No synced tree pages on disk yet. Step forward to initialize{" "}
            <span className="mono">data.db</span>.
          </p>
        )}
      </div>

      {pages.length > 0 && (
        <div className="page-slots-section">
          <div className="sub-row">
            <h3>4 KB Page Slots</h3>
            <span className="sub-hint">Click a page to inspect its keys</span>
          </div>
          <div className="page-strip">
            {pages.map((page) => (
              <button
                key={page.pageId}
                type="button"
                className={`page-pill role-${page.role} ${effectiveSelectedId === page.pageId ? "is-selected" : ""}`}
                onClick={() => setSelectedPageId(page.pageId)}
                aria-pressed={effectiveSelectedId === page.pageId}
              >
                <span className="mono">#{page.pageId}</span>
                <span className="pill-meta">{page.kind}</span>
              </button>
            ))}
          </div>

          {selectedPage && (
            <div className="page-inspector">
              <div className="inspector-head">
                <div>
                  <strong className="mono">Page #{selectedPage.pageId}</strong>{" "}
                  <span className={`mini-badge role-badge-${selectedPage.role}`}>
                    {ROLE_LABELS[selectedPage.role]}
                  </span>
                  {!selectedPage.synced && (
                    <span className="mini-badge is-volatile">Unsynced</span>
                  )}
                </div>

                {selectedPage.historyKeyCount > 0 && (
                  <button
                    type="button"
                    className="link-btn"
                    onClick={() => setShowHistoryKeys((prev) => !prev)}
                  >
                    {showHistoryKeys
                      ? "Hide goal history keys"
                      : `Show +${selectedPage.historyKeyCount} goal history keys`}
                  </button>
                )}
              </div>

              {selectedPage.unreadable ? (
                <p className="inspector-empty">
                  Unreadable page: {selectedPage.unreadable}
                </p>
              ) : (
                <div className="key-chips mono">
                  {(showHistoryKeys
                    ? selectedPage.keys
                    : selectedPage.userKeys
                  ).length === 0 ? (
                    <span className="inspector-empty">
                      {selectedPage.historyKeyCount > 0
                        ? `Contains ${selectedPage.historyKeyCount} internal goal history entries (toggle above to view).`
                        : "Empty page (0 keys)"}
                    </span>
                  ) : (
                    (showHistoryKeys
                      ? selectedPage.keys
                      : selectedPage.userKeys
                    ).map((key, idx) => (
                      <span key={`${key}-${idx}`} className="key-chip">
                        {key === "" ? "−∞ (leftmost)" : key}
                      </span>
                    ))
                  )}
                </div>
              )}
            </div>
          )}
        </div>
      )}
    </section>
  );
}
