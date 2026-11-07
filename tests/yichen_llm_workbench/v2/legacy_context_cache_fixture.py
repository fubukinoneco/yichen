

from core.yichen_llm_workbench.v2.store.store import _LiveProjectionValue


class MemoryCache:
    def __init__(self):
        self.values = {}

    def _cached_live_value(self, execution, namespace, key, builder, **options):
        address = (execution, namespace, key)
        if address in self.values:
            return self.values[address]
        value = builder()
        if options.get("replace_namespace"):
            self.values = {
                candidate: item for candidate, item in self.values.items()
                if candidate[:2] != address[:2]
            }
        self.values[address] = value
        return value

    def _project_live_value(
        self, execution, namespace, lineage, *,
        head_sequence, head_transaction_sha256, builder,
    ):
        cell = self._cached_live_value(
            execution,
            namespace,
            lineage,
            _LiveProjectionValue,
            replace_namespace=True,
        )
        return cell.project(
            sequence=head_sequence,
            head=head_transaction_sha256,
            builder=builder,
        )


def _install_memory_live_cache(monkeypatch, store):
    cache = MemoryCache()
    monkeypatch.setattr(
        type(store),
        "_cached_live_value",
        lambda _self, execution, namespace, key, builder, **options: (
            cache._cached_live_value(
                execution, namespace, key, builder, **options,
            )
        ),
    )
    monkeypatch.setattr(
        type(store),
        "_project_live_value",
        lambda _self, execution, namespace, lineage, **kwargs: (
            cache._project_live_value(
                execution, namespace, lineage, **kwargs,
            )
        ),
    )
    return cache


























