/**
 * The one file the E2EE tests read, the vector the server's tests share,
 * inlined into the bundle.
 * @module
 */
import vector from '../../../../crates/sealskin/tests/fixtures/e2ee/e2ee_v2_vector.json';

export default {
  /**
   * Read a file, as `fs.readFileSync` with an encoding does.
   * @param path The file's path or URL.
   * @returns The vector, as JSON.
   * @throws Error For any other file.
   */
  readFileSync(path: unknown): string {
    const name = String(path);
    if (name.endsWith('e2ee_v2_vector.json')) return JSON.stringify(vector);
    throw new Error(`No file ${name} in a page`);
  },
};
