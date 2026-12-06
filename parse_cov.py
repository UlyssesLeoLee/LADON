with open('lcov.info', 'r') as f:
    content = f.read()

current_file = None
total_lines = 0
covered_lines = 0
results = []

for line in content.split('\n'):
    if line.startswith('SF:'):
        if current_file and total_lines > 0:
            pct = covered_lines * 100 / total_lines
            results.append((current_file, covered_lines, total_lines, pct))
        current_file = line[3:].replace('\\\\', '/')
        total_lines = 0
        covered_lines = 0
    elif line.startswith('LF:'):
        total_lines = int(line[3:])
    elif line.startswith('LH:'):
        covered_lines = int(line[3:])
    elif line.startswith('DA:') and current_file:
        parts = line[3:].split(',')
        if len(parts) == 2:
            count = int(parts[1])
            if count > 0:
                covered_lines += 1

if current_file and total_lines > 0:
    pct = covered_lines * 100 / total_lines
    results.append((current_file, covered_lines, total_lines, pct))

for f, c, t, p in sorted(results, key=lambda x: x[3]):
    if 'src/' in f and 'target' not in f:
        fname = f.split('/')[-1]
        status = " OK" if p >= 90 else " NEEDS WORK"
        print(f'{fname}: {c}/{t} = {p:.2f}%{status}')