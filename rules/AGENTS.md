# FastFS
Batch file ops via `fastfs` MCP to save tokens & turns:
- `read`: `{p,s?,e?,max?,ln?,ol?}` or `files:["a","b"]`
- `write`: `{p,c}` or `files:[{p,c}]`
- `edit`: `{p,ops:[{o,n,all?}],dry?}` or `files:[...]`
- `find`: `{p,q?,d?,ext?,ci?,hid?,m:"f"|"c",pf?,max?,abs?,sz?}`
- `op`: `{op:"stat"|"mkdir"|"mv"|"rm"|"stats",p?,to?,r?}`
