'use strict';
// The benchmark declining to start or to go on because of something about
// the PC (it is in use, another program is encoding, the recorder does not
// take the settings), as opposed to a fault of its own. Exit code 3.

class Refusal extends Error { }

module.exports = { Refusal };
