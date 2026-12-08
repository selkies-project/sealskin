// The one file the E2EE tests read, the vector the server's tests share, inlined into the bundle.
import vector from '../../../../server/tests/e2ee_v2_vector.json';

export default {
  readFileSync(path) {
    const name = String(path);
    if (name.endsWith('e2ee_v2_vector.json')) return JSON.stringify(vector);
    throw new Error(`No file ${name} in a page`);
  },
};
