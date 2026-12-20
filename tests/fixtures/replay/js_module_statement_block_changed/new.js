const fs = require('fs');
const path = require('path');
const { isGitRepo, changedFiles, log, run } = require('./utils');

let input = '';
process.stdin.on('data', chunk => {
  input += chunk;
});

process.stdin.on('end', () => {
  try {
    const options = gitOptions();
    if (!isGitRepo(options)) {
      process.stdout.write(input);
      return;
    }

    // git reports paths from the repository root, so read each file from it.
    const root = run('git rev-parse --show-toplevel', options);
    const files = changedFiles(['\\.js$'], options)
      .filter(file => fs.existsSync(path.join(root, file)))
      .filter(file => !file.includes('vendor'));

    for (const file of files) {
      log(file);
    }
  } catch {
    process.stdout.write(input);
  }
});
