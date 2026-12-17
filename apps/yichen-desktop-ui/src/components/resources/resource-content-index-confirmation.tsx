import { ResourceContentModal } from "./resource-content-modal.js";

export type IndexedSelectionRow = Readonly<{
  key: string;
  name: string;
  packageName?: string;
  blocker: string | null;
}>;

export function IndexConfirmation({
  kind,
  indexed,
  total,
  all = false,
  onChoose,
  onCancel,
}: Readonly<{
  kind: "structure" | "information";
  indexed: readonly IndexedSelectionRow[];
  total: number;
  all?: boolean;
  onChoose: (reindex: boolean) => void;
  onCancel: () => void;
}>) {
  const structure = kind === "structure";
  return (
    <ResourceContentModal
      title={structure ? "已有结构判断结果" : "已有信息索引结果"}
      testId="resource-content-index-confirmation"
      className="resource-content-settings-confirmation"
      showClose={false}
      onDismiss={onCancel}
    >
      <div data-index-kind={kind}>
        <p>
          {all ? `目录范围：${total} 个资源包。` : null}
          {structure
            ? `${indexed.length} 个资源包已有正式资源项。`
            : `${indexed.length} 个资源项已有批准的索引。`}
        </p>
        <ul
          className="resource-content-settings-confirmation__entries"
          aria-label="已索引项"
          tabIndex={0}
        >
          {indexed.map(({ key, name, packageName, blocker }) => (
            <li key={key} data-testid="resource-content-indexed-selection">
              <div>
                <strong>{name}</strong>
                {packageName ? <span>{packageName}</span> : null}
              </div>
              {blocker ? <small>不提交：{blocker}</small> : null}
            </li>
          ))}
        </ul>
        <p>
          {structure
            ? "未判断的资源包按普通结构判断提交。"
            : "未索引的项按普通信息索引提交；已有批准结果保留至新结果获批准。"}
        </p>
        <footer className="resource-content-actions">
          <button
            type="button"
            data-testid="resource-content-index-confirm-yes"
            onClick={() => onChoose(true)}
          >
            是的，重新索引
          </button>
          <button
            type="button"
            data-testid="resource-content-index-confirm-skip"
            onClick={() => onChoose(false)}
          >
            不，跳过已索引项
          </button>
          <button
            type="button"
            data-testid="resource-content-index-confirm-cancel"
            autoFocus
            onClick={onCancel}
          >
            取消
          </button>
        </footer>
      </div>
    </ResourceContentModal>
  );
}
