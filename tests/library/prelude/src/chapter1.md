# Chapter 1

This diagram uses a variable declared in the prelude:

```d2
x.style.fill: ${fill}
```

This diagram overrides it:

```d2
vars: {
  fill: "#654321"
}

y.style.fill: ${fill}
```
