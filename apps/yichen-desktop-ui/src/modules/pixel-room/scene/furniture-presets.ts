import { furniturePresetAssets } from "./animation-presets.js";
import { officialFurnitureDirections } from "./art-pack.js";
import { synchronizeFurnitureStatic } from "./furniture-visual.js";
import {
  defaultFurnitureLight,
  defaultFurnitureShadow,
} from "./lighting-config.js";
import { furnitureCells } from "./spatial.js";
import type {
  ActorActionId,
  FurnitureAction,
  FurnitureDefinition,
  FurnitureUsePoint,
  Point,
} from "./types.js";

export function createFurniturePresets(): FurnitureDefinition[] {
  const status = (
    text: string,
    characterAction: ActorActionId = "idle",
  ): FurnitureAction => ({
    id: "use",
    label: text,
    kind: "status",
    status: text,
    characterAction,
    characterDirection: "auto",
  });
  const content: FurnitureAction = {
    id: "share",
    label: "打开分享",
    kind: "content",
    characterDirection: "auto",
  };
  const animate: FurnitureAction = {
    id: "animate",
    label: "播放动作",
    kind: "animation",
    status: "使用中",
    characterDirection: "auto",
  };
  const presets: FurnitureDefinition[] = [
    {
      id: "bookshelf",
      name: "书架",
      image: "f:bookshelf",
      width: 2,
      height: 1,
      renderHeight: 3,
      blocking: true,
      actions: [
        status("正在看书", "work"),
        {
          id: "shortcut",
          label: "打开软件",
          kind: "module",
          characterAction: "work",
          characterDirection: "auto",
        },
      ],
      frames: [],
      frameMs: 1000,
    },
    {
      id: "desk",
      name: "工作桌",
      image: "f:desk",
      width: 3,
      height: 2,
      blocking: true,
      actions: [
        status("专注工作中", "work"),
        {
          id: "shortcut",
          label: "打开软件",
          kind: "module",
          characterAction: "work",
          characterDirection: "auto",
        },
      ],
      frames: [],
      frameMs: 1000,
    },
    {
      id: "sofa",
      name: "柔软沙发",
      image: "f:sofa",
      width: 3,
      height: 2,
      blocking: true,
      capacity: 3,
      actions: [status("休息一会儿", "sit"), status("等你回来", "sit")].map(
        (a, i) => ({ ...a, id: `sit-${i}` }),
      ),
      frames: [],
      frameMs: 1000,
    },
    {
      id: "tv",
      name: "分享电视",
      image: "f:tv",
      width: 2,
      height: 2,
      blocking: true,
      actions: [content, status("正在看电视"), animate],
      frames: [],
      frameMs: 1000,
    },
    {
      id: "plant",
      name: "窗边绿植",
      image: "f:plant",
      width: 1,
      height: 1,
      renderHeight: 2,
      blocking: true,
      actions: [
        status("照顾绿植", "work"),
        {
          id: "animate",
          label: "浇水",
          kind: "status",
          status: "浇水中",
          characterAction: "work",
          characterDirection: "auto",
        },
      ],
      frames: [],
      frameMs: 1000,
    },
    {
      id: "easel",
      name: "共享画板",
      image: "f:easel",
      width: 2,
      height: 2,
      blocking: true,
      actions: [content, status("画画中", "work")],
      frames: [],
      frameMs: 1000,
    },
    {
      id: "stool",
      name: "小凳子",
      image: "f:stool",
      width: 1,
      height: 1,
      blocking: true,
      capacity: 1,
      actions: [status("坐一会儿", "sit")],
      frames: [],
      frameMs: 1000,
    },
    {
      id: "lamp",
      name: "落地灯",
      image: "f:lamp",
      width: 1,
      height: 1,
      renderHeight: 2,
      blocking: true,
      actions: [
        { ...animate, label: "开灯", status: "灯下阅读" },
        status("灯下阅读", "work"),
      ],
      frames: [],
      frameMs: 1000,
    },
    {
      id: "bed",
      name: "小床",
      image: "f:bed",
      width: 2,
      height: 3,
      blocking: true,
      capacity: 2,
      actions: [
        status("休息中", "lie"),
        {
          id: "sleep",
          label: "睡一会儿",
          kind: "status",
          status: "睡觉中",
          characterAction: "lie",
          characterDirection: "auto",
        },
      ],
      frames: [],
      frameMs: 1000,
    },
    {
      id: "table",
      name: "茶几",
      image: "f:table",
      width: 2,
      height: 1,
      blocking: true,
      actions: [status("喝杯茶"), content],
      frames: [],
      frameMs: 1000,
    },
    {
      id: "chair",
      name: "木椅",
      image: "f:chair",
      width: 1,
      height: 1,
      renderHeight: 2,
      blocking: true,
      capacity: 1,
      actions: [
        status("阅读中", "work-seated"),
        {
          id: "shortcut",
          label: "打开软件",
          kind: "module",
          characterAction: "work-seated",
          characterDirection: "auto",
        },
      ],
      frames: [],
      frameMs: 1000,
    },
    {
      id: "door",
      name: "房间门",
      image: "f:door",
      width: 1,
      height: 1,
      renderHeight: 2,
      blocking: false,
      actions: [],
      frames: [],
      frameMs: 1000,
    },
    {
      id: "fireplace",
      name: "温暖壁炉",
      image: "f:fireplace",
      width: 3,
      height: 1,
      renderHeight: 3,
      blocking: true,
      actions: [
        status("壁炉旁取暖"),
        { ...animate, label: "点亮壁炉", status: "烤火中" },
      ],
      frames: [],
      frameMs: 1000,
    },
    {
      id: "kitchen",
      name: "小厨房",
      image: "f:kitchen",
      width: 3,
      height: 2,
      renderHeight: 3,
      blocking: true,
      actions: [
        status("准备餐点", "work"),
        { ...content, label: "看看食谱", characterAction: "work" },
      ],
      frames: [],
      frameMs: 1000,
    },
    {
      id: "fridge",
      name: "冰箱",
      image: "f:fridge",
      width: 1,
      height: 1,
      renderHeight: 3,
      blocking: true,
      actions: [status("看看食材", "work")],
      frames: [],
      frameMs: 1000,
    },
    {
      id: "dining",
      name: "共享餐桌",
      image: "f:dining",
      width: 3,
      height: 2,
      blocking: true,
      capacity: 4,
      actions: [status("一起吃饭"), content],
      frames: [],
      frameMs: 1000,
    },
    {
      id: "sideboard",
      name: "木餐边柜",
      image: "f:sideboard",
      width: 3,
      height: 1,
      renderHeight: 2,
      blocking: true,
      actions: [status("整理物品", "work"), content],
      frames: [],
      frameMs: 1000,
    },
    {
      id: "rug",
      name: "编织地毯",
      image: "f:rug",
      width: 3,
      height: 2,
      blocking: false,
      actions: [],
      frames: [],
      frameMs: 1000,
    },
    {
      id: "window",
      name: "明亮窗户",
      image: "f:window",
      width: 3,
      height: 1,
      renderHeight: 2,
      blocking: false,
      actions: [status("望向窗外")],
      frames: [],
      frameMs: 1000,
    },
    {
      id: "painting",
      name: "墙边挂画",
      image: "f:painting",
      width: 2,
      height: 1,
      renderHeight: 2,
      blocking: false,
      actions: [{ ...content, label: "看看画作" }],
      frames: [],
      frameMs: 1000,
    },
    {
      id: "server",
      name: "北辰工作站",
      image: "f:server",
      width: 1,
      height: 1,
      renderHeight: 3,
      blocking: true,
      actions: [status("查看工作状态")],
      frames: [],
      frameMs: 1000,
    },
    {
      id: "coatstand",
      name: "玄关衣架",
      image: "f:coatstand",
      width: 1,
      height: 1,
      renderHeight: 2,
      blocking: true,
      actions: [status("出门准备")],
      frames: [],
      frameMs: 1000,
    },
    {
      id: "coffee",
      name: "咖啡小站",
      image: "f:coffee",
      width: 2,
      height: 1,
      renderHeight: 2,
      blocking: true,
      actions: [
        status("喝杯咖啡"),
        {
          id: "shortcut",
          label: "打开软件",
          kind: "module",
          characterAction: "work",
          characterDirection: "auto",
        },
      ],
      frames: [],
      frameMs: 1000,
    },
    {
      id: "books-low",
      name: "矮书柜",
      image: "f:books-low",
      width: 2,
      height: 1,
      renderHeight: 2,
      blocking: true,
      actions: [status("翻阅资料", "work")],
      frames: [],
      frameMs: 1000,
    },
    {
      id: "cushion",
      name: "软坐垫",
      image: "f:cushion",
      width: 1,
      height: 1,
      blocking: true,
      capacity: 1,
      actions: [status("歇一会儿", "sit")],
      frames: [],
      frameMs: 1000,
    },
    {
      id: "bench",
      name: "双人长椅",
      image: "f:bench",
      width: 3,
      height: 1,
      renderHeight: 2,
      blocking: true,
      capacity: 2,
      actions: [status("坐着聊一会儿", "sit")],
      frames: [],
      frameMs: 1000,
    },
    {
      id: "flowers",
      name: "一束鲜花",
      image: "f:flowers",
      width: 1,
      height: 1,
      renderHeight: 2,
      blocking: true,
      actions: [status("照料花草", "work")],
      frames: [],
      frameMs: 1000,
    },
    {
      id: "basket",
      name: "收纳篮",
      image: "f:basket",
      width: 1,
      height: 1,
      blocking: true,
      actions: [status("整理收纳", "work"), content],
      frames: [],
      frameMs: 1000,
    },
  ];
  return presets.map((preset) => {
    const directionImages = officialFurnitureDirections(preset.id);
    const definition: FurnitureDefinition = {
      ...preset,
      image: directionImages?.down ?? preset.image,
      directionImages,
      layer: "object",
      capacity: preset.capacity ?? 1,
    };
    if (
      ["desk", "sofa", "tv", "easel", "kitchen", "dining"].includes(
        definition.id,
      )
    ) {
      definition.renderHeight = preset.renderHeight ?? preset.height;
      definition.height = 1;
    }
    if (definition.id === "bed") {
      definition.height = 2;
      definition.renderHeight = 3;
    }
    if (definition.id === "rug") {
      definition.layer = "floor";
      definition.capacity = 1;
    }
    if (["window", "painting"].includes(definition.id))
      definition.layer = "wall";
    if (
      [
        "bookshelf",
        "tv",
        "easel",
        "table",
        "window",
        "painting",
        "coffee",
      ].includes(definition.id)
    )
      definition.capacity = 4;
    definition.usePoints = officialFurnitureUsePoints(definition);
    definition.cellRules = furnitureCells(definition);
    definition.shadow = defaultFurnitureShadow(definition);
    definition.light = defaultFurnitureLight(definition);
    return withDefaultFurnitureAnimations(definition);
  });
}

function officialFurnitureUsePoints(
  definition: FurnitureDefinition,
): FurnitureUsePoint[] {
  const make = (
    index: number,
    down: Point,
    left: Point,
    up: Point,
    right: Point,
  ): FurnitureUsePoint => ({
    id: `use-${index + 1}`,
    label: `使用点 ${index + 1}`,
    positions: { down, left, up, right },
  });
  if (definition.id === "sofa")
    return [0.2, 0.5, 0.8].map((x, index) =>
      make(
        index,
        { x, y: 0.64 },
        { x: 0.52, y: [0.27, 0.51, 0.75][index]! },
        { x: 1 - x, y: 0.68 },
        { x: 0.48, y: [0.75, 0.51, 0.27][index]! },
      ),
    );
  if (definition.id === "bench")
    return [0.2, 0.8].map((x, index) =>
      make(
        index,
        { x, y: 0.63 },
        { x: 0.52, y: [0.27, 0.75][index]! },
        { x: 1 - x, y: 0.67 },
        { x: 0.48, y: [0.75, 0.27][index]! },
      ),
    );
  if (definition.id === "bed")
    return [0.27, 0.73].map((x, index) =>
      make(
        index,
        { x, y: 0.5 },
        { x: 0.74, y: [0.44, 0.7][index]! },
        { x: 1 - x, y: 0.72 },
        { x: 0.26, y: [0.7, 0.44][index]! },
      ),
    );
  if (definition.id === "chair")
    return [
      make(
        0,
        { x: 0.5, y: 0.64 },
        { x: 0.54, y: 0.65 },
        { x: 0.5, y: 0.63 },
        { x: 0.46, y: 0.65 },
      ),
    ];
  if (["stool", "cushion"].includes(definition.id))
    return [
      make(
        0,
        { x: 0.5, y: 0.52 },
        { x: 0.5, y: 0.52 },
        { x: 0.5, y: 0.52 },
        { x: 0.5, y: 0.52 },
      ),
    ];
  if (!definition.actions.length) return [];
  const height = definition.renderHeight ?? definition.height;
  const down = {
    x: 0.5,
    y: Math.min(0.9, (height - definition.height + 0.5) / height),
  };
  const sideHeight = definition.width + height - definition.height;
  const side = {
    x: 0.5,
    y: Math.min(
      0.9,
      (height - definition.height + definition.width / 2) / sideHeight,
    ),
  };
  return [make(0, down, side, down, side)];
}

function withDefaultFurnitureAnimations(
  definition: FurnitureDefinition,
): FurnitureDefinition {
  const kind = definition.id === "sideboard" ? "cabinet" : definition.id;
  const preset = furniturePresetAssets(kind);
  const clip = (name: string) => preset?.clips[name];
  const action = (
    id: string,
    label: string,
    name: string,
  ): FurnitureAction => ({
    id,
    label,
    kind: "animation",
    animation: clip(name),
    characterDirection: "auto",
  });
  const actions: FurnitureAction[] = definition.actions.map((item) => ({
    ...item,
  }));
  if (definition.id === "lamp") {
    if (actions[0]) actions[0] = { ...actions[0], animation: clip("on") };
    actions.push(action("off", "关灯", "off"));
  } else if (definition.id === "tv") {
    for (const item of actions)
      if (item.id === "use" || item.id === "animate")
        item.animation = clip("play");
    actions.push(action("stop", "关闭电视", "stop"));
  } else if (definition.id === "fireplace") {
    for (const item of actions)
      if (item.id === "animate") item.animation = clip("warm");
    actions.push(action("off", "熄灭炉火", "off"));
  } else if (kind === "cabinet") {
    actions.push(
      action("open", "打开柜门", "open"),
      action("close", "关上柜门", "close"),
    );
  }
  const defaultAnimationActionId =
    definition.id === "tv" || definition.id === "fireplace"
      ? "animate"
      : definition.id === "lamp"
        ? "off"
        : kind === "cabinet"
          ? "close"
          : undefined;
  return synchronizeFurnitureStatic({
    ...definition,
    actions,
    frames: [],
    ...(defaultAnimationActionId ? { defaultAnimationActionId } : {}),
    ...(preset?.directionImages
      ? { directionImages: { ...preset.directionImages } }
      : {}),
  });
}
