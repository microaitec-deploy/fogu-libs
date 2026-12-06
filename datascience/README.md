# datascience

NumPy-style arrays, pandas-style data frames and machine learning for Fogu,
with no Python involved. Use it when a Fogu script has to crunch numbers: load
a CSV, clean and filter it, group and join tables, query it with SQL, compute
statistics and linear algebra, train a classifier, regressor or clustering
model and check how good it is, then draw a chart to SVG or PNG. The work runs
in a native Rust library (`ndarray`, `smartcore`, an in-memory SQLite), so
grouping, joins, SQL, training and matrix math run at native speed.

It has three modules, imported by name:

| Module | Import | For |
| --- | --- | --- |
| arrays | `import np from "datascience/array"` | n-dimensional float arrays, vector math, statistics, linear algebra |
| data frames | `import df from "datascience/dataframe"` | tables: CSV/JSON, filters, derived columns, group-by, joins, SQL, charts |
| machine learning | `import ml from "datascience/ml"` | classification, regression, clustering, train/test split, metrics, scaling |

`import ds from "datascience"` gathers all three as `ds.array`, `ds.dataframe`
and `ds.ml`.

## Quick start

```sh
fogu add datascience
```

```fogu
import df from "datascience/dataframe"
import ml from "datascience/ml"

const sales = df.fromCsv("city,qty,price\nLisbon,10,4.5\nPorto,30,0.8\nFaro,5,4.5\n")?
const withTotal = sales.withColumn("total", "qty * price")
print(withTotal.sort("total", { desc: true }).toString())
print("revenue:", withTotal.sum("total"))

const model = ml.train("knn", [[1, 1], [1, 2], [8, 8], [9, 8]], ["small", "small", "big", "big"], { k: 3 })?
const label = model.predict([7, 9])?
print("[7, 9] is", label)
```

Output (`fogu examples/01-quickstart.fg`):

```text
   city    qty  price  total
0  Lisbon   10    4.5     45
1  Porto    30    0.8     24
2  Faro      5    4.5   22.5
[3 rows x 4 columns]
revenue: 91.5
[7, 9] is big
```

Things to know from the start:

- Functions that can fail operationally (reading a file, bad CSV, SQL errors,
  a singular matrix, a model that cannot be fitted) return an `error` value:
  use `?` or `const [v, err] = …`. Programming mistakes (wrong argument types,
  unknown columns) stop the program with a `panic:` message.
- Print arrays, frames and models with `.toString()`: `print(a)` shows the
  wrapper struct, not the data. Use `.toList()`, `.col(name)`, `.toRows()`
  to get plain Fogu values back.
- Write `const x = f()?` and then use `x`, rather than `f()?.method()`
  (`?.` is optional chaining in Fogu).

## Examples

Every example is a runnable file in [`examples/`](examples), with small
sample data in [`examples/data/`](examples/data). Run them from the library
folder (the CSV paths are relative to it):

```sh
cd datascience          # the library folder
fogu examples/02-arrays.fg
```

Outputs below are the real ones; every example uses seeds where randomness is
involved, so they print the same text on every run. Files the examples write
go to `examples/out/` (ignored by git).

### 1. Quick start

The program above: [`examples/01-quickstart.fg`](examples/01-quickstart.fg).

### 2. Arrays: vector math and statistics

Element-wise math, per-axis statistics, masks and a linear system, without
writing a single loop.

```fogu
import np from "datascience/array"

// daily temperatures (°C) for two cities, one row per city
const temps = np.array([[18, 21, 24, 22, 19], [25, 27, 30, 29, 26]])
print("shape:", temps.shape, "size:", temps.size)

// element-wise math: Celsius → Fahrenheit
print("fahrenheit:", temps.mul(1.8).add(32).round(1).toList())

// statistics: overall, per row (axis 1) and per column (axis 0)
print("mean:", temps.mean(), "max:", temps.max())
print("per city mean:", temps.mean(1).toList())
print("per day spread:", temps.max(0).sub(temps.min(0)).toList())
print("std per city:", temps.std(1).round(2).toList())

// boolean masks are arrays of 1/0; `where` picks values
const hot = temps.gt(25)
print("hot days per city:", hot.sum(1).toList())
print("capped at 25:", np.where(hot, 25, temps).toList())

// vectors and matrices
const v = np.array([3, 4])
print("norm:", v.norm(), "dot:", v.dot(np.array([1, 2])))
const m = np.array([[2, 1], [1, 3]])
const mInv = m.inv()?                // an error value if m is singular
print("inverse:", mInv.round(3).toList(), "det:", m.det())
print("solve m·x = [3, 5]:", mInv.dot(np.array([3, 5])).round(3).toList())

// generated data (seeded, so the output is the same every run)
print("linspace:", np.linspace(0, 1, 5).toList())
print("random:", np.random([2, 3], { seed: 42 }).round(3).toList())
```

```text
shape: [2, 5] size: 10
fahrenheit: [[64.4, 69.8, 75.2, 71.6, 66.2], [77, 80.6, 86, 84.2, 78.8]]
mean: 24.1 max: 30.0
per city mean: [20.8, 27.4]
per day spread: [7, 6, 6, 7, 7]
std per city: [2.14, 1.85]
hot days per city: [0, 4]
capped at 25: [[18, 21, 24, 22, 19], [25, 25, 25, 25, 25]]
norm: 5.0 dot: 11.0
inverse: [[0.6, -0.2], [-0.2, 0.4]] det: 5.0
solve m·x = [3, 5]: [0.8, 1.4]
linspace: [0, 0.25, 0.5, 0.75, 1]
random: [[0.982, 0.37, 0.407], [0.52, 0.344, 0.501]]
```

Arrays hold float64 values; `toList()` prints whole numbers without the `.0`.

### 3. Load a CSV and inspect it

The first thing to do with any data set: its size, columns, a few rows,
summary statistics and missing values.

```fogu
import df from "datascience/dataframe"

const sales = df.readCsv("examples/data/sales.csv")?
print("shape:", sales.shape)
print("columns:", sales.columns)
print(sales.head(4).toString())

// one row as a map, one column as a list
print("first row:", sales.row(0))
print("products:", sales.unique("product").col("product"))

// summary statistics of the numeric columns
print(sales.describe().toString())

// missing values: the last row has no `units`
print("rows with no units:", sales.filter("isNil(units)").toRows())
print("units (missing = 0):", sales.fillNil({ units: 0 }).sum("units"))
```

```text
shape: [16, 5]
columns: [date, region, product, units, price]
   date        region  product  units  price
0  2026-01-05  North   coffee      12    4.5
1  2026-01-05  South   tea          8    3.2
2  2026-01-12  North   tea          5    3.2
3  2026-01-12  East    coffee      20    4.5
[4 rows x 5 columns]
first row: {date: 2026-01-05, price: 4.5, product: coffee, region: North, units: 12}
products: [coffee, tea, cake]
   stat     units   price
0  count       15      16
1  mean       9.8  5.8875
2  std     5.1713  3.6909
3  min          3     3.2
4  median       9     4.5
5  max         20    12.0
[6 rows x 3 columns]
rows with no units: [{date: 2026-02-23, price: 3.2, product: tea, region: North, units: nil}]
units (missing = 0): 147
```

Text that is already in memory goes through `df.fromCsv(text)`; JSON files
through `df.readJson(path)`. Empty CSV cells become `nil`.

### 4. Filter, derive columns and sort

Filters and new columns are small expressions (a string) evaluated natively
on every row.

```fogu
import df from "datascience/dataframe"

const raw = df.readCsv("examples/data/sales.csv")?
const sales = raw.dropNil()            // skip the row with a missing value

// a derived column from an expression
const orders = sales.withColumn("revenue", "round(units * price, 2)")

// big coffee orders, highest revenue first
const bigCoffee = orders
    .filter("product == 'coffee' and units >= 14")
    .sort("revenue", { desc: true })
    .selectColumns("date", "region", "units", "revenue")
print(bigCoffee.toString())

// conditional labels and string functions
const labeled = orders.withColumn("size", "if(units >= 10, 'large', 'small')")
print(labeled.selectColumns("date", "region", "units", "size").head(5).toString())
print("February rows:", orders.filter("startsWith(date, '2026-02')").rows)

// sort by several columns: region, then units
print(orders.sort(["region", "units"]).selectColumns("region", "product", "units").head(6).toString())
```

```text
   date        region  units  revenue
0  2026-01-12  East       20       90
1  2026-02-09  East       18       81
2  2026-01-19  South      15     67.5
3  2026-02-09  North      14       63
[4 rows x 4 columns]
   date        region  units  size 
0  2026-01-05  North      12  large
1  2026-01-05  South       8  small
2  2026-01-12  North       5  small
3  2026-01-12  East       20  large
4  2026-01-19  South      15  large
[5 rows x 4 columns]
February rows: 7
   region  product  units
0  East    cake         5
1  East    tea          9
2  East    coffee      18
3  East    coffee      20
4  North   tea          5
5  North   cake         6
[6 rows x 3 columns]
```

The full expression language is listed under [Expressions](#expressions).

### 5. Group by and aggregate

Totals and averages per category, the most common report there is.

```fogu
import df from "datascience/dataframe"

const raw = df.readCsv("examples/data/sales.csv")?
const sales = raw.withColumn("revenue", "units * price")

// { outputColumn: "agg" } aggregates the column of the same name;
// { outputColumn: [column, "agg"] } names the source column
const byRegion = sales.groupBy("region", {
    revenue: "sum",
    orders: ["date", "count"],
    avgUnits: ["units", "mean"],
}).sort("revenue", { desc: true })
print(byRegion.toString())

// group by two keys
print(sales.groupBy(["region", "product"], { units: "sum" }).sort(["region", "product"]).head(6).toString())

// quick counts and single values
print(sales.valueCounts("product").toRows())
print("best product:", sales.groupBy("product", { revenue: "sum" }).sort("revenue", { desc: true }).row(0))
print("median units:", sales.median("units"), "distinct regions:", sales.nunique("region"))
```

```text
   region  avgUnits  orders  revenue
0  East        13.0       4    259.8
1  North       9.25       5      205
2  South        9.0       4    161.1
3  West      7.3333       3    119.9
[4 rows x 4 columns]
   region  product  units
0  East    cake         5
1  East    coffee      38
2  East    tea          9
3  North   cake         6
4  North   coffee      26
5  North   tea          5
[6 rows x 3 columns]
[{count: 6, product: coffee}, {count: 6, product: tea}, {count: 4, product: cake}]
best product: {product: coffee, revenue: 405}
median units: 9 distinct regions: 4
```

Aggregations: `sum mean median min max count std var nunique first last`
(`count` skips `nil`). The output columns follow the keys, then the
aggregates in alphabetical order (Fogu maps are ordered by key). Sort the
result if the row order matters.

### 6. Joins and SQL

Combine a fact table with a lookup table, then ask the same question in SQL.

```fogu
import df from "datascience/dataframe"

const raw = df.readCsv("examples/data/sales.csv")?
const sales = raw.withColumn("revenue", "units * price")
const regions = df.readCsv("examples/data/regions.csv")?

// revenue per region, joined with each region's manager and target
const perRegion = sales.groupBy("region", { revenue: "sum" })
const report = perRegion
    .join(regions, "region")
    .withColumn("pctOfTarget", "round(revenue / target * 100, 1)")
    .sort("pctOfTarget", { desc: true })
print(report.toString())
print("below target:", report.filter("revenue < target").col("manager"))

// the same question in SQL (in-memory SQLite; the frame is `df`, others are named)
const q = "SELECT r.manager, round(sum(s.units * s.price), 2) AS revenue " +
    "FROM df s JOIN r ON r.region = s.region " +
    "GROUP BY r.manager ORDER BY revenue DESC"
const bySql = sales.sql(q, { r: regions })?
print(bySql.toString())

// SQL errors are values, not crashes
const [_bad, err] = sales.sql("SELECT nope FROM df")
print("error:", err.message)

// build a frame from Fogu data (a map of columns or a list of rows)
const extra = df.frame({ region: ["North", "Central"], bonus: [50, 30] })
print(report.join(extra, "region", { how: "left" }).selectColumns("region", "manager", "bonus").toString())
```

```text
   region  revenue  manager  target  pctOfTarget
0  South     161.1  Bruno       150        107.4
1  East      259.8  Carla       250        103.9
2  North       205  Ana         200        102.5
3  West      119.9  Diego       120         99.9
[4 rows x 5 columns]
below target: [Diego]
   manager  revenue
0  Carla      259.8
1  Ana        205.0
2  Bruno      161.1
3  Diego      119.9
[4 rows x 2 columns]
error: df.sql: error returned from database: (code: 1) no such column: nope
   region  manager  bonus
0  South   Bruno      nil
1  East    Carla      nil
2  North   Ana         50
3  West    Diego      nil
[4 rows x 3 columns]
```

`join(other, on, { how })` takes `how: "inner"` (default), `"left"`,
`"right"` or `"outer"`; columns with the same name get a `suffix`.

### 7. Regression: predict a number

Predict house prices from size, rooms and age; compare models on rows they
did not see during training.

```fogu
import np from "datascience/array"
import df from "datascience/dataframe"
import ml from "datascience/ml"

// round a number to d decimals (negative d: to tens, hundreds, thousands…)
fn round(x, d) {
    return np.array([x]).round(d).toList()[0]
}

const houses = df.readCsv("examples/data/houses.csv")?
const X = houses.array("size_m2", "rooms", "age")    // 2-D array, one row per house
const y = houses.col("price")

// hold out 25% of the rows to measure the models on data they did not see
const sp = ml.split(X, y, { test: 0.25, seed: 7 })
print("train rows:", len(sp.xTrain), "test rows:", len(sp.xTest))

for kind in ["linear", "ridge", "forestRegressor"] {
    const model = ml.train(kind, sp.xTrain, sp.yTrain, { seed: 1, trees: 50 })?
    const pred = model.predict(sp.xTest)?
    print(`${kind}: R² ${round(ml.r2(sp.yTest, pred), 3)}, mean abs error ${round(ml.mae(sp.yTest, pred), 0)}`)
}

// fit on all rows and price a new house: 100 m², 3 rooms, 10 years old
const model = ml.train("linear", X, y)?
const price = model.predict([100, 3, 10])?
print("estimated price:", round(price, -3))
```

```text
train rows: 12 test rows: 4
linear: R² 0.996, mean abs error 3601
ridge: R² 0.972, mean abs error 12089
forestRegressor: R² 0.924, mean abs error 17059
estimated price: 215000
```

`predict` takes one row (returns one value) or a list of rows / 2-D array
(returns a list).

### 8. Classification, metrics and saving a model

Train a random forest on the iris flowers, read its report and confusion
matrix, then save it and load it back.

```fogu
import df from "datascience/dataframe"
import ml from "datascience/ml"
import fs from "fogu:fs"

const iris = df.readCsv("examples/data/iris.csv")?
const X = iris.array("sepal_length", "sepal_width", "petal_length", "petal_width")
const y = iris.col("species")
print("classes:", iris.valueCounts("species").toRows())

const sp = ml.split(X, y, { test: 0.3, seed: 3 })
const model = ml.train("forest", sp.xTrain, sp.yTrain, { trees: 30, seed: 1 })?
const pred = model.predict(sp.xTest)?
print("truth:     ", sp.yTest)
print("predicted: ", pred)
print("accuracy:", ml.accuracy(sp.yTest, pred))
print(ml.report(sp.yTest, pred))

// compare a few model kinds on the same split
for kind in ["logistic", "knn", "tree", "naiveBayes"] {
    const m = ml.train(kind, sp.xTrain, sp.yTrain, { k: 3, seed: 1 })?
    print(kind, m.score(sp.xTest, sp.yTest)?)
}

// where does k-nearest-neighbors go wrong? (rows: truth, columns: predicted)
const knn = ml.train("knn", sp.xTrain, sp.yTrain, { k: 3 })?
const knnPred = knn.predict(sp.xTest)?
print(ml.confusion(sp.yTest, knnPred))

// models are saved as JSON and loaded back with ml.load
fs.mkdir("examples/out")?
model.save("examples/out/iris-forest.json")?
const loaded = ml.load("examples/out/iris-forest.json")?
const flower = loaded.predict([6.1, 2.9, 4.7, 1.4])?
print(loaded.toString(), "→", flower)
```

```text
classes: [{count: 7, species: setosa}, {count: 7, species: versicolor}, {count: 7, species: virginica}]
truth:      [versicolor, versicolor, virginica, versicolor, versicolor, setosa]
predicted:  [versicolor, versicolor, virginica, versicolor, versicolor, setosa]
accuracy: 1.0
{setosa: {f1: 1.0, precision: 1.0, recall: 1.0, support: 1}, versicolor: {f1: 1.0, precision: 1.0, recall: 1.0, support: 4}, virginica: {f1: 1.0, precision: 1.0, recall: 1.0, support: 1}}
logistic 1.0
knn 0.8333333333333334
tree 1.0
naiveBayes 0.5
{labels: [setosa, versicolor, virginica], matrix: [[1, 0, 0], [0, 3, 1], [0, 0, 1]]}
<Model forest features=4> → versicolor
```

With only 21 rows the test set has 6 flowers, so scores jump in steps of 1/6;
use more data for real decisions. Class labels can be strings, ints or bools.

### 9. Clustering with scaled features

Find groups of similar customers without labels. Scaling first keeps a
large-valued column (spend) from drowning out a small one (visits).

```fogu
import np from "datascience/array"
import df from "datascience/dataframe"
import ml from "datascience/ml"

// customers: yearly spend (€) and visits per month — very different scales
const customers = df.frame({
    id: [1, 2, 3, 4, 5, 6, 7, 8, 9],
    spend: [120, 150, 130, 2400, 2600, 2550, 900, 950, 1000],
    visits: [1, 2, 1, 3, 4, 3, 12, 14, 13],
})
const X = customers.array("spend", "visits")

// standardize each column to mean 0, std 1 so `spend` does not dominate
const scaler = ml.scaler(X)
print("column means:", np.array(scaler.mean).round(2).toList())
const scaled = scaler.transform(X)

const km = ml.train("kmeans", scaled, nil, { k: 3, seed: 3 })?
const groups = km.predict(scaled)?
const labeled = customers.withColumn("group", groups)
print(labeled.toString())

// describe each group
const summary = labeled.groupBy("group", { customers: ["id", "count"], spend: "mean", visits: "mean" })
print(summary.sort("spend").toString())

// min-max scaling maps each column to 0..1
const mm = ml.scaler(X, { method: "minmax" })
print("customer 7 in 0..1:", np.array(mm.transform([[900, 12]])).round(3).toList())
```

```text
column means: [1200, 5.89]
   id  spend  visits  group
0   1    120       1      2
1   2    150       2      2
2   3    130       1      2
3   4   2400       3      0
4   5   2600       4      0
5   6   2550       3      0
6   7    900      12      1
7   8    950      14      1
8   9   1000      13      1
[9 rows x 4 columns]
   group  customers      spend  visits
0      2          3   133.3333  1.3333
1      1          3      950.0    13.0
2      0          3  2516.6667  3.3333
[3 rows x 4 columns]
customer 7 in 0..1: [[0.315, 0.846]]
```

Cluster numbers are arbitrary labels: the same groups may get other numbers
with another `seed`.

### 10. Charts to SVG and PNG

`f.plot(...)` turns columns into a `fogu:plot` figure; `save` picks the format
from the extension (`.svg`, `.png`, `.jpg`, `.webp`).

```fogu
import df from "datascience/dataframe"
import plot from "fogu:plot"
import fs from "fogu:fs"

fs.mkdir("examples/out")?
const raw = df.readCsv("examples/data/sales.csv")?
const sales = raw.withColumn("revenue", "units * price")

// bar chart: revenue per region (f.plot returns a fogu:plot Figure)
const byRegion = sales.groupBy("region", { revenue: "sum" }).sort("revenue", { desc: true })
const bars = byRegion.plot("bar", "region", "revenue", { title: "Revenue by region", width: 600, height: 360 })
bars.ylabel("€")
bars.save("examples/out/revenue-by-region.svg")?
bars.save("examples/out/revenue-by-region.png")?

// line chart: weekly revenue and units (x must be numeric, so number the weeks)
const perDate = sales.groupBy("date", { revenue: "sum", units: "sum" }).sort("date")
const weekNo = []
for i in 0..perDate.rows {
    weekNo.push(i + 1)
}
const weekly = perDate.withColumn("week", weekNo)
const fig = weekly.plot("line", "week", ["revenue", "units"], { title: "Weekly sales", width: 600, height: 360 })
fig.hline(weekly.mean("revenue"), { color: "gray" })    // average revenue
fig.save("examples/out/weekly-sales.svg")?

// histogram of order sizes (charts need numbers: drop the row with a missing
// value) and a donut chart of units per product
sales.dropNil().plot("hist", "units", { bins: 5, title: "Units per order" }).save("examples/out/units-hist.svg")?
const perProduct = sales.groupBy("product", { units: "sum" })
perProduct.plot("pie", "product", "units", { donut: true }).save("examples/out/units-by-product.svg")?

const files = fs.list("examples/out")?
for name in files.sort() {
    if name.ends_with(".svg") || name.ends_with(".png") {
        print(name)
    }
}
```

```sh
fogu examples/10-plot.fg
```

```text
revenue-by-region.png
revenue-by-region.svg
units-by-product.svg
units-hist.svg
weekly-sales.svg
```

Kinds: `line scatter area bar` (one series per y column), `hist` (one column)
and `pie` (labels column, values column). The figure is a regular `fogu:plot`
Figure: add titles, lines and text, or get the SVG text with `fig.svg()`.

## API reference

"→ error" means an `error` value is returned (`const [v, err] = …` or `?`);
other failures stop the program.

### datascience/array (`np`)

| Function / method | Result |
| --- | --- |
| `np.array(nestedList) · zeros(shape) · ones(shape) · full(shape, v) · eye(n)` | NdArray |
| `np.arange(stop) · arange(start, stop, step) · linspace(a, b, n)` | NdArray |
| `np.random(shape, { seed }) · randn(shape, { seed })` | NdArray (uniform 0..1 / normal) |
| `np.concat([arrays], axis = 0) · stack([arrays], axis = 0) · where(mask, a, b)` | NdArray |
| fields `a.shape · a.ndim · a.size`; method `a.T()` | list · int · int · NdArray |
| `a.toList() · toString() · reshape(shape \| dims…) · flatten() · transpose() · copy()` | `reshape` accepts `-1` for one dimension |
| `a.get(i, j…) · set(i, j…, v) · row(i) · col(j) · slice(start, end, axis)` | `set` changes `a` in place; negative indexes count from the end |
| `a.add(x) · sub · mul · div · pow · mod · maximum · minimum` | NdArray; `x` is a number, list or array (broadcasting) |
| `a.gt(x) · ge · lt · le · eq · ne` | NdArray of 1/0 |
| `a.dot(b) · matmul(b) · inv() · det() · norm()` | `inv` → error when singular |
| `a.sum(axis?) · mean · std · var · min · max · prod · argmin · argmax · cumsum()` | number, or NdArray with an axis |
| `a.sqrt() · exp · log · abs · sin · cos · tanh · sigmoid · floor · ceil · neg · round(d) · clip(lo, hi) · sort() · unique()` | NdArray |
| `a.free() · close() · handle()` | release the native object |
| `np.load() · loadLibrary() · setLibrary(p) · libraryPath() · handles() · freeAll()` | library and handles |

### datascience/dataframe (`df`)

| Function / method | Result |
| --- | --- |
| `df.frame(rows \| { column: [values] }, { columns })` | DataFrame; rows are maps or lists |
| `df.fromCsv(text, csvOptions) · readCsv(path, csvOptions) · readJson(path)` | DataFrame · error |
| `df.concat([frames])` | DataFrame (columns are unioned) |
| fields `f.shape · f.columns · f.rows · f.length` | |
| `f.toString(maxRows = 20)` | the printable table |
| `f.head(n = 5) · tail(n) · slice(start, end) · row(i) · col(name) · toRows() · toMap() · array(columns…)` | `array`: a 2-D NdArray for `ml` |
| `f.selectColumns(cols…) · drop(cols…) · rename({ old: "new" })` | DataFrame |
| `f.filter(expr) · where(expr) · withColumn(name, expr \| list \| value) · assign(…)` | DataFrame |
| `f.sort(col \| [cols], { desc })` | DataFrame |
| `f.groupBy(keys, { out: "agg" \| out: [column, "agg"] })` | DataFrame |
| `f.join(other, on, { how, suffix }) · concat(other)` | DataFrame |
| `f.unique(cols?) · dropNil(cols?) · fillNil(value \| { col: value }) · valueCounts(col) · describe()` | DataFrame (`dropNa`/`fillNa` are aliases) |
| `f.sum(col) · mean · median · min · max · count · std · var · nunique` | value |
| `f.sql(query, { name: otherFrame })` | DataFrame · error (in-memory SQLite; the frame is `df`) |
| `f.toCsv(path?) · toJson(path?)` | str without a path · nil · error |
| `f.plot(kind, x, y \| [ys], figureOptions)` | a `fogu:plot` Figure |
| `f.free() · close() · handle()` | release the native object |

#### Expressions

Used by `filter`, `where` and `withColumn`: column names (`` `odd name` ``
in backticks), numbers, `'text'`, `+ - * / %`, `== != < <= > >=`,
`and or not`, and the functions `abs round floor sqrt lower upper trim len
contains startsWith endsWith isNil coalesce str num in if min max`.

### datascience/ml (`ml`)

| Function / method | Result |
| --- | --- |
| `ml.train(kind, X, y, options)` | Model · error |
| `model.predict(X \| row) · model.score(X, y)` | list \| value · float (accuracy or R²) |
| fields `model.kind · features · classes`; `model.toString()` | |
| `model.save(path) · ml.load(path)` | nil · Model · error (JSON file) |
| `ml.split(X, y, { test = 0.25, seed, shuffle = true })` | `{ xTrain, xTest, yTrain, yTest }` |
| `ml.accuracy(t, p) · confusion(t, p) · report(t, p)` | classification metrics |
| `ml.mse(t, p) · mae(t, p) · r2(t, p)` | regression metrics |
| `ml.scaler(X, { method = "standard" \| "minmax" })` | Scaler: `transform(X) · inverse(X)`, fields `mean std min max` |
| `ml.models` | the model kinds |
| `ml.loadLibrary() · setLibrary(p) · libraryPath() · handles() · freeAll()` | library and handles |

Model kinds:

| Task | Kinds | Useful options |
| --- | --- | --- |
| classification | `logistic knn tree forest naiveBayes svm` | `k` (knn, at least 2), `trees`, `seed` |
| regression | `linear ridge forestRegressor` | `trees`, `seed` |
| clustering | `kmeans` (pass `nil` as `y`) | `k`, `seed` |

`X` is a list of rows or a 2-D NdArray (`f.array(cols…)`); class labels may
be any str/int/bool. `svm` is a binary classifier (exactly two classes; more
returns an error).

## Troubleshooting / FAQ

**`cannot resolve '.../datascience/dataframe'`.** The package is not
installed for this project: run `fogu add datascience` in the project folder
(next to its `fogu.json`). To use a local checkout instead, set `FOGU_LIBS`
to the folder that contains `datascience/`
(`FOGU_LIBS=/path/to/libs fogu script.fg`).

**`print(a)` shows `NdArray{…}` instead of numbers.** Print `a.toString()`
or `a.toList()` (same for frames and models). Fogu structs have no display hook.

**`a.T` does not work.** It is a method: `a.T()` (or `a.transpose()`).

**Where is `df.from` / `f.select`?** `from` and `select` are Fogu keywords:
use `df.frame(...)` and `f.selectColumns(...)`.

**`ml.load` opens a model, so how do I preload the library?** `ml.loadLibrary()`
(`np.load()` in the array module).

**`error: ... k should be > 1`.** `knn` needs `k` of at least 2; the error
comes from smartcore as a value, so `ml.train(...)?` stops the script.

**`line: expected numbers` / `hist: expected numbers, got 'nil'`.** Chart
x/y values must be numbers without `nil`: use `bar` for text categories, add
a numeric column, or `dropNil()` first.

**The program stops with "native library not found".** The native library is
looked for, on the first call, in this order:

1. `setLibrary(path)` called by the program (a file or a folder);
2. `$FOGU_DATASCIENCE_LIB` (a file or the folder that holds it);
3. relative to the main program's project root (the nearest `fogu.json`):
   `.`, `libs/datascience/` and `fogu_modules/datascience/`, each with
   `native/target/release/<file>` and `native/lib/<file>`;
4. `$FOGU_LIBS/datascience/native/{target/release,lib}/<file>`;
5. `$FOGU_HOME/libs/datascience/native/{target/release,lib}/<file>`
   (`$FOGU_HOME` defaults to `~/.fogu`);
6. `$FOGU_HOME/fogu_modules/datascience@*/native/target/release/<file>`
   (packages installed by `fogu add`).

The message lists the paths it tried. Build the library (see
[Building the native library](#building-the-native-library)) or point
`FOGU_DATASCIENCE_LIB` at a built file. Call `np.load()` first to get the
failure as an `error` value; `np.libraryPath()` says which file was loaded.

**Memory keeps growing in a long-running program.** Arrays, frames, models
and scalers live in the native library and are not garbage-collected (Fogu has
no finalizers), including intermediate results such as `a.mul(10)` in
`a.mul(10).add(1)`. `x.free()` (alias `close()`) releases one object (using it
afterwards stops the program), `np.freeAll()` (also `df.freeAll()`,
`ml.freeAll()`) releases all of them, and `np.handles()` counts the live ones.
Scripts can ignore this; servers and loops should free what they create.

**It is slow in a tight loop.** Each call crosses into the native library
with its arguments and result encoded as JSON, about 25–30 µs per call, and
building a big array or frame from Fogu lists costs serialization (a
20 000 × 2 array: ~20 ms; a 5 000-row frame from maps: ~70 ms). The work
inside the library (grouping, joins, SQL, training, linear algebra) is native.
Keep data in arrays/frames and chain whole-column operations instead of
looping over rows in Fogu.

## Limitations

- Arrays are float64 only; there are no integer, string or boolean arrays
  (comparisons give 1/0).
- Frame cells hold what JSON can: numbers, strings, bools, `nil`, lists and
  maps. Durations, buffers, functions and structs are stored as text; map cells
  come back with sorted keys.
- No date/time column type: dates are text (sortable when ISO formatted;
  `startsWith(date, '2026-02')` filters a month).
- No computed fields or display hooks: `a.T()` is a method and objects print
  with `.toString()`.
- Native objects must be freed by hand in long-running programs (see above).
- Charts need numeric x values for `line`, `scatter` and `area`.
- Model kinds and options are those of smartcore (no neural networks,
  gradient boosting or cross-validation helpers).
- `df.sql` needs the library built with SQL support (the default); without it,
  `sql` returns an error.

## Building the native library

The native half is a Rust `cdylib` (`native/`, built on `ndarray`,
`smartcore`, `serde_json` and an in-memory SQLite) reached **only through
`fogu:ffi`** with a small JSON-based C ABI. You need Rust (stable, edition
2024) and a C compiler (SQLite is compiled from source for `df.sql`):

```sh
cd native
cargo build --release
```

The library lands in `native/target/release/`. Without SQL support (no C
compiler needed): `cargo build --release --no-default-features`.

Check that everything works:

```sh
fogu tests/run.fg        # output tests
fogu test                # handle lifetime tests (tests/handles.test.fg)
cd native && cargo test  # the C API
```

| OS | File | Note |
| --- | --- | --- |
| Linux | `libfogu_datascience.so` | |
| macOS | `libfogu_datascience.dylib` | |
| Windows | `fogu_datascience.dll` | no `lib` prefix |

The Fogu side picks the file name from `Fogu.os` / `ffi.suffix`.
Cross-compiling (install the target with `rustup target add …` and a C
cross-compiler for SQLite, e.g. `mingw-w64` for Windows):

```sh
cargo build --release --target x86_64-pc-windows-gnu      # → target/x86_64-pc-windows-gnu/release/fogu_datascience.dll
cargo build --release --target aarch64-unknown-linux-gnu  # → target/aarch64-unknown-linux-gnu/release/libfogu_datascience.so
cargo build --release --target aarch64-apple-darwin       # on a Mac (or with osxcross)
```

A cross-compiled file is not in `target/release/`; copy it to `native/lib/`
(also searched) or point `FOGU_DATASCIENCE_LIB` at it.

### C API

`native/include/fogu_datascience.h`:

```c
const char *fds_call(const char *request_json);  /* {"op": "array.add", "args": [...]} → {"ok": …} | {"err": "…"} | {"fatal": "…"} */
void        fds_release(uint64_t handle);         /* frees one native object */
uint64_t    fds_count(void);                      /* live native objects */
```

Native objects travel as `{"$h": id, "$t": "array" | "frame" | "model" | "scaler"}`;
NaN and infinities as `{"$f": "nan" | "inf" | "-inf"}`. The string returned by
`fds_call` belongs to the library (a thread-local buffer, valid until the next
call on that thread): callers never free it. `err` is an operational failure
(Fogu returns an `error` value), `fatal` a programming error (Fogu stops the
program). Operation names: `np.*`, `array.*`, `df.*`, `frame.*`, `ml.*`,
`model.*`, `scaler.*`, `handle.*` (see the header).

## Migrating from `fogu:array`, `fogu:dataframe`, `fogu:ml`

This library replaces the modules that used to be built into the Fogu binary.
The API and the output are the same (the old conformance tests in `tests/`
print byte-for-byte the same text), except for these points, each caused by a
limit of the language:

| Old | Now | Why |
| --- | --- | --- |
| `import np from "fogu:array"` | `import np from "datascience/array"` | external library |
| `print(a)`, `print(f)`, `print(model)` | `print(a.toString())` etc. | structs have no display hook |
| `a.T` (field) | `a.T()` (or `a.transpose()`) | no computed getters |
| `df.from(...)` | `df.frame(...)` | `from` is a keyword |
| `f.select(...)` | `f.selectColumns(...)` | `select` is a keyword |
| `ml.load` / library loading | `ml.loadLibrary()` opens the native library early | `ml.load` already loads model files |
| objects freed automatically | `free()` / `freeAll()` | no finalizers |
| errors stopped the program with the message | same message, prefixed `panic:` | a Fogu library stops a program with `panic` |
| `typeof(a)` was the native object type | `struct` | wrappers are Fogu structs |

Model files saved by the old `fogu:ml` load unchanged.

## Layout

```text
datascience/
  fogu.json  main.fg  array.fg  dataframe.fg  ml.fg
  _objects.fg     wrapper structs, JSON encoding/decoding
  _native.fg      library lookup and the fogu:ffi calls
  native/         Rust crate fogu_datascience (cdylib) + include/fogu_datascience.h
  examples/       01-quickstart.fg … 10-plot.fg, data/ (sample CSVs), out/ (generated, ignored)
  tests/          *.fg + *.out, handles.test.fg, run.fg
```

## License

MIT © 2026 Edmilson Soares — see [LICENSE](LICENSE).
