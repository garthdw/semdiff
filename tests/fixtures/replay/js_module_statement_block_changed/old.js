const fs = require('fs');
const { isGitRepo, changedFiles, log } = require('./utils');

let input = '';
process.stdin.on('data', chunk => {
  input += chunk;
});

process.stdin.on('end', () => {
  try {
    if (!isGitRepo()) {
      process.stdout.write(input);
      return;
    }

    const files = changedFiles(['\\.js$'])
      .filter(file => fs.existsSync(file))
      .filter(file => !file.includes('vendor'));

    for (const file of files) {
      log(file);
    }
  } catch {
    process.stdout.write(input);
  }
});
