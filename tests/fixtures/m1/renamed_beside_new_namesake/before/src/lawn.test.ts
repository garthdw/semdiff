import { Bed } from 'garden-kits';
import { Template } from 'garden-kits/blueprints';

const ENV = { section: '1', corner: 'nw-gate-1' };

/**
 * Establishes the lawn patch. The climate key is corner
 * scoped even though Hedge 53 is global.
 */
const lawnTemplates = () => {
  const bed = new Bed({ climate: { zone: 'x' } });
  const patch = new Patch(bed, 'Plot', { env: ENV });
  return { lawn: Template.fromPatch(patch) };
};

const frontFence = (template: Template) => {
  return template.findMaterials('Oak::Slats::Fences');
};
