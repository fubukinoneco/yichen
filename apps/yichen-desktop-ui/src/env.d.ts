declare const __YICHEN_UI_VERSION__: string;

declare module "*.css";

declare module "*.png" {
  const imageUrl: string;
  export default imageUrl;
}

declare module "*.css?inline" {
  const cssText: string;
  export default cssText;
}
