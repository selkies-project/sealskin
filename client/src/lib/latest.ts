/**
 * Which of several questions a page asked was the last: what a view shows
 * follows the choice made last, whatever order the answers come in.
 * @module
 */

/**
 * Tell the last question of a view from the ones before it.
 * @returns A function to call as a question is asked; what it returns says whether no other was asked since.
 */
export function latest(): () => () => boolean {
  let asked = 0;
  return () => {
    const turn = ++asked;
    return () => turn === asked;
  };
}
