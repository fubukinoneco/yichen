# Windows 软件内更新兼容规则

**兼容责任在新版本，不在旧客户端。** 旧端实现稳定的签名、下载、切换和数据保护规则；发布方用新产物声明并验证哪些已发布旧版本可以直接升。本地 Setup、在线直升和同版本修复是不同的能力，不能相互代签。0.2.1 → 0.2.2 只以标准本地 Setup 做验收，不为未经验证的在线路径发布报价。

1. 保留每个已发行版本的原始清单字节、构建标识、可信签名公钥、完整可恢复程序和源码输入。下一版必须明确列出自己测试过的来源构建。版本号相近、文件名相同，不足以说明能升级。
2. **数据合同完全相同：** 沿用标准的签名更新说明、签名差分索引、框架文件卷，以及旧客户端对来源、清单、程序字节和冷切换的验证。不因编译器或 UI 代码发生变化而要求用安装器。客户端只接受更高的正式版本和签名所列的精确来源。
3. **实现有变，但读写格式和恢复语义确实不变：** 不把旧摘要填入新清单。用本次新源码生成真实目录，审查全部变化，保留旧数据读回、新数据冷重启读回、中断恢复、仅框架更新四项实测证据。审核人明确确认不需要迁移后，才可针对这一来源生成下述声明。未出具声明、源/目标身份改变、少列任何变化、目录结构或数据版本改变，原维护器都应拒绝。自动计算出新摘要不等于批准。
4. **真正改变数据格式、权限边界、目录所有权或持久化语义：** 不得使用实现兼容声明。先实现并验证专用迁移（含恢复），如旧端没有所需能力，采用经过验证的过渡版或本地 Setup；不得关闭验证强制直升。不得将默认安装虚拟环境加入框架修复或更新。
5. 在原版本的隔离安装上用未来的真实产物验证：取消不落盘、签名错误不取程序、正常更新后数据与设置读回、再次冷启动、损坏文件的同版修复；涉及模型时还要检查用户删除、替换的模型保持原状。未签发布版本、测试签名和离线夹具不得当作已上线实升记录。真实签名只在发行方授权的入口操作。

## 下一版发布流程

- 用原来发行的旧更新器跑 `yichen-updater check-forward-edge <旧版封存程序目录> <新版封存程序目录>`（从 0.2.2 提供）。命令核对运行的是旧清单中的更新器，只读两份清单和更新器字节。`metadata_compatible_only` 只代表旧端认识声明，不证明已下载、已安装或业务数据可读。再用同一旧程序和真实旧版合成数据完成步骤 5；只通过 Setup 的前驱不得声明在线直升。
- `--online-framework` 默认生成仅修复的更新说明。只有桌面在线验收通过后，才用 `--online-source-build-id` 列出经过验证的精确来源。单一来源再用 `--online-source-manifest` 绑定其原始清单，在审核过的发布 plan 同时填写 `source_manifest_sha256`。新旧两份原始清单、签名目标和验收回执需一并留档。
- 差分是传输优化，不是数据迁移许可。未变文件在本地核对后复用；缺失或不同的完整成员从签名差分索引取得并验哈希。HTTP 200 只可替代覆盖整个已签名分卷的单成员请求，部分请求仍须是准确的 206。若目标不能直升，可以发布已验证的中间版本或提供标准 Setup；签名、长度或哈希异常必须中止，不能把它当线路不兼容重试另一种不受验证的方式。
- 新版能读旧数据与旧版能读新版写入是两项不同能力。新版写入后不应自动换回旧程序并覆盖数据；专用转换由新版的数据所有者实现，先检查、再备份、最后提交，明确可恢复的边界。参考 [Chromium Omaha 协议](https://chromium.googlesource.com/chromium/src/+/main/docs/updater/protocol_4.md)、[MSIX 的数据与降级说明](https://learn.microsoft.com/en-us/windows/msix/desktop/managing-your-msix-deployment-targetdevices#downgrade)和 [PostgreSQL 的新版预检与恢复流程](https://www.postgresql.org/docs/18/pgupgrade.html)。

## 审查文件

未来构建采用正常 v2 update 配方。只有第 3 类变化才使用可选参数 `-ForwardCodecReviewRoot`，不需要为一般更新填写。每个已审定前驱建立一个以完整源 build ID 命名的子目录，放入原始 `source-manifest.json`、审核人填写的 `approval.json` 和四份原始测试回执。输入不从公网获取；输出只包含有界的审查声明和证据摘要，不打包测试数据和用户资料。

`approval.json` 使用字段 `reviewer`（公开测试代号）、`disposition: reviewed_program_only_no_migration`、`source_build_id`、`source_manifest_sha256`、`target_version`、`target_source_revision`、`changes` 和 `checks`。`changes` 须按目录顺序列出**全部**发生变化的三元组 `[source_id, old_sha256, new_sha256]`；`checks` 是四个检查名到各自原始 JSON 文件 SHA-256 的映射。

检查名为 `old_data_readback`、`new_data_reopened`、`interrupted_recovery`、`framework_only_update`。每份同名 `.json` 至少要包含 `status: passed`、`check`、`source_manifest_sha256`、`target_version`、`target_source_revision`，另行保存真实观察和批准记录。生成器能查验标识和字节，不能替代人判定证据是否证明语义兼容。

构建器将 `docs/maintenance/forward/<源 build ID>/{review,evidence}.json` 纳入目标程序的封存清单，因此也被签名差分绑定，不改变旧基础启动器读取的清单结构。支持此规则的维护器从双方清单重算允许的源摘要变化，对应审核文件的长度、哈希和证据绑定必须精确相符；即使有签名，也不接受目录所有者、持久格式、选择器、根路径或其他维护字段发生变化。取消授权的源构建不得再出现在后续更新声明中。
