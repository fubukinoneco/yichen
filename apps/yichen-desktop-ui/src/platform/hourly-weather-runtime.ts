import { invokeDesktopCommand } from "./ipc-client.js";

const HOURLY_WEATHER_CURRENT_COMMAND = "weather.hourly_current";

export type HourlyWeatherCurrent = Readonly<{
  temperature_c: number;
  weather_code: number;
}>;

export type HourlyWeatherCurrentRequest = Readonly<{
  latitude: number;
  longitude: number;
}>;

export interface HourlyWeatherRuntimePort {
  current(latitude: number, longitude: number): Promise<HourlyWeatherCurrent>;
}

type HourlyWeatherCommandInvoker = (
  tauriCommand: string,
  protocolCommand: string,
  payload: HourlyWeatherCurrentRequest,
) => Promise<HourlyWeatherCurrent>;

export function createHourlyWeatherRuntime(
  invokeCommand: HourlyWeatherCommandInvoker = invokeDesktopCommand,
): HourlyWeatherRuntimePort {
  return {
    current(latitude, longitude) {
      return invokeCommand(
        "hourly_weather_current",
        HOURLY_WEATHER_CURRENT_COMMAND,
        { latitude, longitude },
      );
    },
  };
}

export const hourlyWeatherRuntime = createHourlyWeatherRuntime();
