const verbatimDrive=/^\\\\\?\\[A-Za-z]:\\/;
const nonordinaryPart=/[<>:"|?*\/\x00-\x1f]|[. ]$|^(?:con|prn|aux|nul|conin\$|conout\$|(?:com|lpt)[1-9\u00b9\u00b2\u00b3]) *(?:\.|$)/i;

// Node's native realpath and the Rust host can spell the same drive differently.
// UNC, device and verbatim-only names are not aliases for ordinary drive paths.
export function ordinaryDriveSpelling(value){
  if(process.platform!=='win32'||!verbatimDrive.test(value))return value;
  const parts=value.slice(7).split('\\');
  if(parts.slice(0,-1).some(part=>!part)||parts.some(part=>nonordinaryPart.test(part)))return value;
  return value.slice(4);
}
