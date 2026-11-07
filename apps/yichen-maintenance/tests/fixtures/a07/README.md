# A07 Sealed Source Metadata

The original yichen-release-manifest.json is unchanged. Its identity and
catalog are fixed independently of the current bundled owner catalog:

- Build: c35615da9dfb2055ee94f7a24f94f3ed09345c1f2b05c1a3cad753930cdb9730
- Original manifest SHA256: 12fba956c40534cbd0499a8e787952cb6f9b3e7cff74d9062e721b656fe86737
- Canonical source catalog SHA256: 795e4799dd022a41c11249cda375c96d88ccea580dfac4c7c243958275a333d3

The catalog pin is derived from the exact manifest's
maintenance.persistent_owner_catalog, using compact UTF-8 JSON with
recursively sorted object keys and unchanged array order. This identifies a
historical source only. The separate A08 fixture anchors the approved historic
target; recognizing A07 does not admit a transition to a current target.
