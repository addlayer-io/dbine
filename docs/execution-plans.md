# Execution plans

**Estimated plan** (Cmd+L or Ctrl+L) and **Run with actual plan**
(Cmd+Shift+L or Ctrl+Shift+L) show the plan of each statement in the
**Execution plan** tab of the results. The optimizer shows the same view for
each version it compares. Every engine's plan is read into the same tree of
operators, so everything below works the same on every engine that gives a
plan; each figure appears where the engine reports it.

## Look here first

Above the plan, **Look here first** lists up to five findings, by impact:

- **The operator that takes most of the plan:** its self share of the time,
  or of the optimizer's cost when the plan wasn't run. It shows from 15 %.
- **The worst misestimate:** the operator whose actual rows were furthest
  from the estimate, and how many more there are.
- **The engine's own warnings:** spills to disk, implicit conversions,
  missing indexes, joins without a predicate… The same warning on several
  operators is one line, on the heaviest of them.
- **A big full read:** a scan of 100,000 rows or more that weighs 10 % or
  more of the plan, when nothing above already points at it.

**Go** shows the operator in the diagram: it opens what was collapsed,
selects it and centers it.

## Misestimates

An operator is a misestimate when its actual rows and the rows estimated for
all its executions are 10 times or more apart, with at least 100 rows of
difference. The rule is the same for every engine. **Misestimates** in the
plan's bar steps through them, the worst first; on a tie, the deepest
operator comes first, because the operators above it inherit its mistake.
The selected operator's properties say how far off it was.

**Update statistics…**, next to the worst misestimate and in the operator's
properties, opens the engine's own statement that refreshes the optimizer's
statistics of the tables involved in a new query tab. DBine never runs it.
Where the engine has no such statement, the option isn't shown (see the
list in [engine-support.md](engine-support.md#engines-without-refreshing-statistics-from-the-plan)).

## Self time

Each operator shows its **self time**: what it took without the operators
that feed it. Engines report time in two ways, and DBine reads both:

- **With what's below:** PostgreSQL, MySQL, Oracle, SQL Server in row mode,
  MongoDB… An operator's self time is its time minus its children's.
- **Per operator:** DuckDB, Trino, SQL Server in batch mode, MariaDB, Drill,
  Dremio, Couchbase, Neo4j… The engine's figure is the self time, and the
  time with what's below is added up from it.

When children add up to more than their parent, because they ran in
parallel, the self time is zero rather than negative. Per-loop figures are
multiplied by the loops, so times and rows are totals for the whole run.
The bar on each operator is its own share of the time when the plan ran
with times, and of the optimizer's cost otherwise.

## Views

- **Diagram:** the operators as a tree, the statement on the left and what
  feeds it to the right, with arrows as thick as the rows through them and
  the costliest path highlighted.
- **Time:** a flame graph. Each operator is as wide as its time together
  with the operators that feed it, and as red as its self time. Click a block
  to see its properties; double-click to go to it in the diagram. A plan
  without times uses the optimizer's cost.
- **Operators:** a table of the operators with their self time, their share,
  their self cost, actual and estimated rows, executions and misestimate.
  **By operator** lists them one by one; **By table** adds up the operators
  that read each table, and **By type** those of each type of operator.
  Click a column to sort by it.
- **Original plan:** the engine's own plan as it came, to copy or save
  (`.sqlplan` for SQL Server, which Management Studio opens).

## Export

**Export** saves the plan as:

- **PNG** or **SVG:** the diagram as it's shown, with what's collapsed left
  out, in light colours.
- **HTML:** one page with nothing outside it: the statement, the findings,
  the diagram, the operators and each one's properties, and the original
  plan.

**Hide values** takes the data out first, so the plan can be sent to
someone else: the statement's strings and numbers, and the values compared
in conditions (filters, index conditions, the original plan's constants and
parameter values) become `?`. Names of tables, columns and indexes, and the
plan's own figures (rows, costs, times), stay.
