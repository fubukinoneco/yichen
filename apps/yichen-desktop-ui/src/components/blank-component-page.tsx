import { Box, FolderOpen } from "lucide-react";
import { useEffect, useId, useState } from "react";
import { blankComponentRuntime, type BlankComponentInfo } from "../platform/blank-component-runtime.js";
import "./blank-component-page.css";

export function BlankComponentPage({ name, path }: Readonly<{ name: string; path: string }>) {
  const heading = useId();
  return <section className="blank-component-page" aria-labelledby={heading}>
    <div className="blank-component-page__body">
      <header>
        <span className="blank-component-page__mark"><Box size={24} aria-hidden="true" /></span>
        <h1 id={heading} dir="auto">{name}</h1>
      </header>
      <dl>
        <dt><FolderOpen size={16} aria-hidden="true" />数据目录</dt>
        <dd><code dir="ltr">{path}</code></dd>
      </dl>
    </div>
  </section>;
}

export function BlankComponentSurface({ componentId, bindingId, revision }: Readonly<{
  componentId: string; bindingId: string; revision: number;
}>) {
  const [info, setInfo] = useState<BlankComponentInfo | null>();
  useEffect(() => {
    let active = true;
    void blankComponentRuntime.info(componentId, bindingId, revision).then((result) => {
      if (active) setInfo(result.component_id === componentId ? result : null);
    }, () => { if (active) setInfo(null); });
    return () => { active = false; };
  }, [componentId, bindingId, revision]);
  if (info === undefined) return <div className="component-renderer-state" role="status">正在读取组件</div>;
  if (info === null) return <div className="component-renderer-state" role="alert">组件信息不可用。</div>;
  return <BlankComponentPage name={info.name} path={info.data_path} />;
}
