import {
  ArrowRight,
  Check,
  ChevronLeft,
  ChevronRight,
  Folder,
  FolderPlus,
  Home,
  Pencil,
  Settings2,
  Star,
  Trash2,
  X,
} from "lucide-react";
import type { ReactNode } from "react";
import { useEffect, useMemo, useState } from "react";
import type { LibraryCollection, LibraryKind } from "./library.js";
import {
  addLibraryFolder,
  filterLibraryItems,
  paginateLibraryItems,
  removeLibraryFolder,
  renameLibraryFolder,
  toggleLibraryFavorite,
  toggleLibraryFolderItem,
} from "./library.js";

interface LibraryItem {
  id: string;
  name: string;
}
type BrowserItem<T> =
  | { id: string; name: string; asset: T }
  | { id: string; name: string; folderId: string };

export function LibraryBrowser<T extends LibraryItem>({
  kind,
  items,
  collection,
  selectedId,
  busy = false,
  commands,
  renderItem,
  onSelect,
  onOpen,
  onChange,
  onNotice,
}: {
  kind: LibraryKind;
  items: readonly T[];
  collection: LibraryCollection;
  selectedId?: string | undefined;
  busy?: boolean | undefined;
  commands?: ReactNode | undefined;
  renderItem: (item: T) => ReactNode;
  onSelect: (id: string) => void;
  onOpen: (id: string) => void;
  onChange: (collection: LibraryCollection) => void;
  onNotice: (text: string) => void;
}) {
  const [scope, setScope] = useState("all");
  const [page, setPage] = useState(1);
  const [folderSelection, setFolderSelection] = useState<string>();
  const [form, setForm] = useState<"new" | "rename" | "archive" | null>(null);
  const [name, setName] = useState("");
  const [folderPage, setFolderPage] = useState(1);
  const folder = collection.folders.find(
    (folder) => `folder:${folder.id}` === scope,
  );
  const selectedFolder =
    folder ??
    collection.folders.find((folder) => folder.id === folderSelection);
  const selected = items.find((item) => item.id === selectedId);
  useEffect(() => {
    if (scope.startsWith("folder:") && !folder) {
      setScope("all");
      setPage(1);
      setForm(null);
      setFolderSelection(undefined);
    }
  }, [scope, folder]);
  const shown = useMemo(() => {
    const assets: BrowserItem<T>[] = filterLibraryItems(
      items,
      collection,
      scope,
    ).map((asset) => ({ id: asset.id, name: asset.name, asset }));
    return scope === "all"
      ? [
          ...collection.folders.map((folder) => ({
            id: `folder:${folder.id}`,
            name: folder.name,
            folderId: folder.id,
          })),
          ...assets,
        ]
      : assets;
  }, [items, collection, scope]);
  const slice = paginateLibraryItems(shown, page);
  const folderSlice = paginateLibraryItems(collection.folders, folderPage);
  function navigate(nextScope: string) {
    setScope(nextScope);
    setPage(1);
    setForm(null);
    setFolderSelection(undefined);
  }
  function change(task: () => LibraryCollection) {
    try {
      onChange(task());
      return true;
    } catch (error) {
      onNotice(error instanceof Error ? error.message : "分类无法保存");
      return false;
    }
  }
  function submitName() {
    if (!name.trim()) return;
    if (
      change(() =>
        form === "rename" && selectedFolder
          ? renameLibraryFolder(collection, selectedFolder.id, name)
          : addLibraryFolder(collection, name, crypto.randomUUID()),
      )
    )
      setForm(null);
  }
  return (
    <div
      className="pixel-tools-library-browser"
      data-library-kind={kind}
      data-library-scope={scope}
      data-library-page={slice.page}
      aria-busy={busy}
    >
      <div className="pixel-tools-library-toolbar">
        <button
          type="button"
          className="pixel-tools-icon-button"
          title="全部素材"
          aria-label="全部素材"
          aria-pressed={scope === "all"}
          onClick={() => navigate("all")}
        >
          <Home size={16} />
        </button>
        <button
          type="button"
          className="pixel-tools-icon-button"
          title="收藏素材"
          aria-label="收藏素材"
          aria-pressed={scope === "favorites"}
          onClick={() => navigate("favorites")}
        >
          <Star size={16} />
        </button>
        <span className="pixel-tools-library-location">
          {folder?.name ?? (scope === "favorites" ? "收藏" : "全部素材")}
        </span>
        <button
          type="button"
          className="pixel-tools-icon-button"
          title="新建文件夹"
          aria-label="新建文件夹"
          disabled={busy || collection.folders.length >= 64}
          onClick={() => {
            setName("");
            setForm("new");
          }}
        >
          <FolderPlus size={16} />
        </button>
        <button
          type="button"
          className="pixel-tools-icon-button"
          title="归入文件夹"
          aria-label="归入文件夹"
          disabled={busy || !selected || collection.folders.length === 0}
          aria-pressed={form === "archive"}
          onClick={() => {
            setFolderPage(1);
            setForm(form === "archive" ? null : "archive");
          }}
        >
          <Folder size={16} />
        </button>
        <button
          type="button"
          className="pixel-tools-icon-button"
          title="查看选中素材详情"
          aria-label="查看选中素材详情"
          disabled={busy || !selected}
          onClick={() => {
            if (selected) onOpen(selected.id);
          }}
        >
          <Settings2 size={16} />
        </button>
        {commands}
      </div>
      {selectedFolder && (
        <div className="pixel-tools-library-folder-controls">
          <Folder size={14} />
          <span>{selectedFolder.name}</span>
          <button
            type="button"
            className="pixel-tools-icon-button"
            title="重命名文件夹"
            aria-label="重命名文件夹"
            disabled={busy}
            onClick={() => {
              setName(selectedFolder.name);
              setForm("rename");
            }}
          >
            <Pencil size={14} />
          </button>
          <button
            type="button"
            className="pixel-tools-icon-button"
            title="删除文件夹"
            aria-label="删除文件夹"
            disabled={busy}
            onClick={() => {
              if (
                window.confirm(
                  `删除文件夹「${selectedFolder.name}」？素材不会删除。`,
                )
              ) {
                change(() =>
                  removeLibraryFolder(collection, selectedFolder.id),
                );
                setFolderSelection(undefined);
              }
            }}
          >
            <Trash2 size={14} />
          </button>
        </div>
      )}
      {(form === "new" || form === "rename") && (
        <form
          className="pixel-tools-library-name-form"
          onSubmit={(event) => {
            event.preventDefault();
            submitName();
          }}
          onKeyDown={(event) => {
            if (event.key === "Escape") {
              event.stopPropagation();
              setForm(null);
            }
          }}
        >
          <input
            aria-label="文件夹名称"
            value={name}
            maxLength={32}
            placeholder={form === "new" ? "新文件夹" : "文件夹名称"}
            onChange={(event) => setName(event.target.value)}
          />
          <button
            type="submit"
            className="pixel-tools-icon-button"
            title="保存文件夹"
            aria-label="保存文件夹"
            disabled={!name.trim()}
          >
            <Check size={16} />
          </button>
          <button
            type="button"
            className="pixel-tools-icon-button"
            title="取消文件夹编辑"
            aria-label="取消文件夹编辑"
            onClick={() => setForm(null)}
          >
            <X size={16} />
          </button>
        </form>
      )}
      {form === "archive" && selected && (
        <fieldset
          className="pixel-tools-library-archive"
          aria-label="素材所属文件夹"
        >
          <div className="pixel-tools-library-folder-controls">
            <span>{selected.name}</span>
            <button
              type="button"
              className="pixel-tools-icon-button"
              title="关闭归档"
              aria-label="关闭归档"
              onClick={() => setForm(null)}
            >
              <X size={15} />
            </button>
          </div>
          {folderSlice.items.map((folder) => (
            <label key={folder.id}>
              <input
                type="checkbox"
                aria-label={`归入 ${folder.name}`}
                checked={folder.itemIds.includes(selected.id)}
                onChange={() =>
                  change(() =>
                    toggleLibraryFolderItem(collection, folder.id, selected.id),
                  )
                }
              />
              <Folder size={14} />
              <span>{folder.name}</span>
            </label>
          ))}
          <div className="pixel-tools-library-pagination">
            <button
              type="button"
              className="pixel-tools-icon-button"
              title="上一页文件夹"
              aria-label="上一页文件夹"
              disabled={folderSlice.page === 1}
              onClick={() => setFolderPage(folderSlice.page - 1)}
            >
              <ChevronLeft size={15} />
            </button>
            <span>
              {folderSlice.page} / {folderSlice.pageCount}
            </span>
            <button
              type="button"
              className="pixel-tools-icon-button"
              title="下一页文件夹"
              aria-label="下一页文件夹"
              disabled={folderSlice.page === folderSlice.pageCount}
              onClick={() => setFolderPage(folderSlice.page + 1)}
            >
              <ChevronRight size={15} />
            </button>
          </div>
        </fieldset>
      )}
      <div className="pixel-tools-library-grid">
        {slice.items.map((item) =>
          "folderId" in item ? (
            <div
              className="pixel-tools-library-entry pixel-tools-library-entry--folder"
              key={item.id}
              data-library-entry="folder"
            >
              <button
                type="button"
                className="pixel-tools-library-item"
                title={item.name}
                aria-label={`文件夹 ${item.name}`}
                aria-pressed={folderSelection === item.folderId}
                onClick={() => setFolderSelection(item.folderId)}
                onDoubleClick={() => navigate(item.id)}
              >
                <Folder size={34} />
                <span>{item.name}</span>
              </button>
              <button
                type="button"
                className="pixel-tools-library-open"
                title={`进入 ${item.name}`}
                aria-label={`进入 ${item.name}`}
                onClick={() => navigate(item.id)}
              >
                <ArrowRight size={13} />
              </button>
            </div>
          ) : (
            <div
              className="pixel-tools-library-entry"
              key={item.id}
              data-library-entry="asset"
              data-resource-id={item.id}
            >
              <button
                type="button"
                className="pixel-tools-library-item"
                title={item.name}
                aria-label={`选择素材 ${item.name}`}
                aria-pressed={selectedId === item.id}
                disabled={busy}
                onClick={() => {
                  setFolderSelection(undefined);
                  onSelect(item.id);
                }}
                onDoubleClick={() => onOpen(item.id)}
              >
                {renderItem(item.asset)}
                <span>{item.name}</span>
              </button>
              <button
                type="button"
                className={`pixel-tools-library-favorite${collection.favorites.includes(item.id) ? " is-favorite" : ""}`}
                title={
                  collection.favorites.includes(item.id) ? "取消收藏" : "收藏"
                }
                aria-label={`${collection.favorites.includes(item.id) ? "取消收藏" : "收藏"} ${item.name}`}
                aria-pressed={collection.favorites.includes(item.id)}
                disabled={busy}
                onClick={() =>
                  change(() => toggleLibraryFavorite(collection, item.id))
                }
              >
                <Star
                  size={13}
                  fill={
                    collection.favorites.includes(item.id)
                      ? "currentColor"
                      : "none"
                  }
                />
              </button>
            </div>
          ),
        )}
      </div>
      {slice.total === 0 && (
        <div className="pixel-tools-library-empty">暂无素材</div>
      )}
      <div className="pixel-tools-library-pagination">
        <span>{slice.total} 项</span>
        <button
          type="button"
          className="pixel-tools-icon-button"
          title="上一页素材"
          aria-label="上一页素材"
          disabled={slice.page === 1}
          onClick={() => setPage(slice.page - 1)}
        >
          <ChevronLeft size={16} />
        </button>
        <span>
          {slice.page} / {slice.pageCount}
        </span>
        <button
          type="button"
          className="pixel-tools-icon-button"
          title="下一页素材"
          aria-label="下一页素材"
          disabled={slice.page === slice.pageCount}
          onClick={() => setPage(slice.page + 1)}
        >
          <ChevronRight size={16} />
        </button>
      </div>
    </div>
  );
}
