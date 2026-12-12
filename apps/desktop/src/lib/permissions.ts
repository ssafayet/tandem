import type { PermissionStatus } from "../bindings/PermissionStatus";

/** Whether a permission lets Tandem use the device. Windows needs no screen permission
 *  ("notRequired"), so checks must never be for "granted" alone. */
export const usable = (status: PermissionStatus | undefined) => status === "granted" || status === "notRequired";
