# cartcalc

A small shopping cart library. All amounts are whole won.

```python
from cartcalc import Cart

cart = Cart()
cart.add("pen", 1000, 2)
cart.add("book", 12000)
cart.remove("pen")
print(cart.subtotal(), cart.shipping(), cart.total())
```

- Shipping costs 3,000 won. Orders of 30,000 won or more ship free.
- Run the tests with `make test`.
