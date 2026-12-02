export { credit as previewCredit } from './parts.json';
import panelData from './panel.json';
import controls from '../../../../catalog/bodies/x70/controls.json';
import { panelBootCombos } from '../../src/cameras/boot-options';
import type { PhysicalControls } from 'fujimod';
import type { DevicePanel } from '@fujimod/emulator-ui/ui/layout';
export const panel: DevicePanel = {
  ...(panelData as DevicePanel),
  combos: panelBootCombos(controls as PhysicalControls, ['sd', 'firmware_update', 'service']),
};
// No preview screenshot ships with this repository.
export const preview: string | undefined = undefined;

export const sdBoot = true;
