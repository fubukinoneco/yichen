// Import only pure header parsers, never image-size's filesystem entry point.

import { JPG } from "image-size/dist/types/jpg.js";
import { PNG } from "image-size/dist/types/png.js";
import { WEBP } from "image-size/dist/types/webp.js";
import { OFFICE_BUDGETS, type OfficeRasterAsset } from "../contracts/models.js";

export type OfficeRasterDimensions = Readonly<{
  width: number;
  height: number;
}>;

export function inspectOfficeRasterBytes(
  bytes: Uint8Array,
  mime: OfficeRasterAsset["mime"],
): OfficeRasterDimensions {
  if (!bytes.byteLength || bytes.byteLength > OFFICE_BUDGETS.maxAssetBytes)
    throw new Error("office.asset_byte_budget");
  const ascii = (start: number, count: number) =>
    String.fromCharCode(...bytes.slice(start, start + count));
  const has = (...values: number[]) =>
    values.every((value, index) => bytes[index] === value);
  const parser =
    mime === "image/png"
      ? PNG
      : mime === "image/jpeg"
        ? JPG
        : mime === "image/webp"
          ? WEBP
          : undefined;
  if (
    !parser ||
    (mime === "image/png" && !has(137, 80, 78, 71, 13, 10, 26, 10)) ||
    (mime === "image/jpeg" && !has(255, 216, 255)) ||
    (mime === "image/webp" &&
      !(ascii(0, 4) === "RIFF" && ascii(8, 4) === "WEBP")) ||
    !parser.validate(bytes)
  )
    throw new Error("office.asset_mime_mismatch");
  const { width, height } = parser.calculate(bytes);
  if (
    !Number.isSafeInteger(width) ||
    !Number.isSafeInteger(height) ||
    !width ||
    !height ||
    width < 1 ||
    height < 1 ||
    width > OFFICE_BUDGETS.maxAssetDimension ||
    height > OFFICE_BUDGETS.maxAssetDimension ||
    width * height > OFFICE_BUDGETS.maxAssetPixels
  )
    throw new Error("office.asset_pixel_budget");
  return { width, height };
}

export function inspectOfficeRasterAsset(
  asset: OfficeRasterAsset,
): OfficeRasterDimensions & Readonly<{ bytes: Uint8Array }> {
  if (
    !Number.isSafeInteger(asset.byteLength) ||
    asset.byteLength < 1 ||
    asset.byteLength > OFFICE_BUDGETS.maxAssetBytes ||
    typeof asset.dataBase64 !== "string" ||
    asset.dataBase64.length > Math.ceil(OFFICE_BUDGETS.maxAssetBytes / 3) * 4 ||
    asset.dataBase64.length % 4 !== 0 ||
    !/^[A-Za-z0-9+/]*={0,2}$/u.test(asset.dataBase64)
  )
    throw new Error("office.invalid_asset_encoding");
  const decoded = atob(asset.dataBase64);
  if (decoded.length !== asset.byteLength)
    throw new Error("office.asset_byte_length_mismatch");
  const bytes = Uint8Array.from(decoded, (character) =>
    character.charCodeAt(0),
  );
  return { bytes, ...inspectOfficeRasterBytes(bytes, asset.mime) };
}
