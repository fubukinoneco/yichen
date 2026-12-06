export interface RoomClock {
  now: () => Date;
  label?: string | undefined;
}
export const LOCAL_CLOCK: RoomClock = Object.freeze({ now: () => new Date() });
