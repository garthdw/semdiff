import { Bed } from 'garden-kits';
import { Template } from 'garden-kits/blueprints';

const ENV = { section: '1', corner: 'nw-gate-1' };

/**
 * Establishes the lawn patch. The climate key is corner
 * scoped even though Hedge 53 is global.
 */
const buildLawnTemplates = () => {
  const bed = new Bed({ climate: { zone: 'x' } });
  const patch = new Patch(bed, 'Plot', { env: ENV });
  return { lawn: Template.fromPatch(patch) };
};

// Build is slow and plans only read the templates, so share one build per file.
let cached: ReturnType<typeof buildLawnTemplates> | undefined;
const lawnTemplates = () => (cached ??= buildLawnTemplates());

const frontFence = (template: Template) => {
  return template.findMaterials('Oak::Slats::Fences');
};
