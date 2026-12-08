import re

with open('lcov.info', 'r') as f:
    content = f.read()

files = {}
current_file = None
for line in content.split('\n'):
    if line.startswith('SF:'):
        current_file = line[3:]
        files[current_file] = {'found': 0, 'hit': 0}
    elif line.startswith('LF:') and current_file:
        files[current_file]['found'] = int(line[3:])
    elif line.startswith('LH:') and current_file:
        files[current_file]['hit'] = int(line[3:])

for f, data in files.items():
    if data['found'] > 0:
        cov = data['hit'] / data['found'] * 100
        fname = f.split('\\')[-1].split('/')[-1]
        if cov < 90:
            print(f'{fname}: {cov:.2f}% ({data["hit"]}/{data["found"]})')
        else:
            print(f'{fname}: {cov:.2f}% ({data["hit"]}/{data["found"]}) OK')